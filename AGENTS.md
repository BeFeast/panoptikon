# AGENTS.md — Panoptikon

## Purpose and layout

Network controller (discovery, asset intelligence, telemetry, MikroTik and pfSense integrations) growing into the Panoptikon Gateway; roadmap: `docs/GATEWAY-ARCHITECTURE.md`. Testing guide: `TESTING.md`; deploy: `DEPLOY.md`.

- `server/` — Rust backend (axum, SQLite)
- `web/` — Next.js frontend (TypeScript, shadcn/ui); `web/tests/e2e/` Playwright tests, `web/e2e/fixtures.ts` shared fixtures (login, setup)
- `agent/` — Rust metrics-collector agent (`panoptikon-agent`); `android/` — Android app (Gradle)
- `routerd-protocol/` — Rust contract types, framing and session state machines for the planned Core↔routerd protocol; pure library, no I/O, used by `routerd/`
- `routerd-engine/` — Rust decision engine (generations, idempotency, `config.plan` with a redacted `state_diff`), commit-confirm (store, guard, boot settle, transactions), event and telemetry streams and simulator for the planned `panoptikon-routerd`; pure library, no I/O, no privileges, refuses every write unless commit-confirm is armed
- `routerd-core-client/` — Rust Core side of the planned Core↔routerd protocol: session manager, reconciliation table, event and telemetry consumer and UI snapshot; pure library, no I/O, tested in memory against `routerd-engine`, nothing uses it at run time yet
- `routerd-transport/` — Rust transports of the planned Core↔routerd protocol: Unix socket of Core (`SO_PEERCRED`, UID 0 is always refused) and mutual TLS 1.3 with SPKI pins (routerd dials, Core listens), one peer policy, enrollment with one-time tokens, certificate renewal and revocation, the break-glass `admin.sock` for UID 0 only, framed connection and session link; one conformance suite runs over both; the only `routerd-*` crate with sockets, no privileges, used by `routerd/`
- `routerd-linux/` — Rust Linux adapters for `routerd-engine`. **Current:** the read-only one, used by `routerd/`: capability probe and observed state from a closed set of commands (`ip`, `nft list`, `systemctl is-active`) and files, no shell, no privileges, refuses every change; also looks up TCP connections and the addresses of the host in `/proc/net/` for the path evidence of a confirm. **Current, as a library only:** the guarded write adapter in `src/write/` for firewall and NAT (nftables), DNS (Unbound) and DHCP (dnsmasq), with durable artifacts, readback, restore and conntrack cleanup (CC-8a and CC-8b). It uses a closed command set. The golden nftables batch is checked in an isolated kernel. **Planned:** a mode of `routerd` and its guard that use it. **Blocked:** interfaces, routes and WAN (CC-8c), VPN (CC-8d), a forwarding mode of `routerd`, and claims about a real device (CC-13)
- `routerd-openwrt/` — Rust read-only OpenWrt adapter for `routerd-engine`, for the planned Panoptikon Edge: capability report per target and observed state from a closed set of commands (`ubus call` of read methods, `uci show`, `df`) and files, no shell, keeps no UCI secrets, refuses every change; tested with recorded output only, nothing uses it at run time yet
- `routerd/` — Rust `panoptikon-routerd` daemon binary of the planned Gateway: `--mode simulator` (device in memory, commit-confirm store in `--state-dir`) or `--mode linux-readonly` (reads the host, answers every change with `operation_unsupported`); `ctl --offline` shows a simulated device, resolves a tainted store, manages the approver keys, makes and imports signed backups and does a factory reset without the daemon; `ctl --admin-socket` (UID 0 only, no option for another user) shows, confirms and reverts the open change of a running daemon and resets the exposure limit; changes no host network in any mode, not packaged or deployed. The same crate has `panoptikon-guard` (reverts the simulated device) and `panoptikon-signer`, a standalone program for an operator: own Ed25519 key, pinned device keys, `inspect` and `sign` of plans that a device has signed, and `digest` of a document. **Current:** the signer works against the simulator and shows the new values from the signed, redacted `state_diff` of the device, and `ctl confirm` at the console needs no approver key and no path evidence. **Planned:** approver keys and local policy over `admin.sock`, a Core that sends requests to the confirm UI and hands approvals to the device (the UI part, CC-7, is there and runs against a simulated API only), packaging. **Blocked:** any approval for a device that forwards packets, until CC-8c, CC-8d and a mode with the write adapter pass the lab gates, and with it the claim that an approval protects a `high` change against a compromised Core there
- `scripts/` — build and deploy scripts
- `.forgejo/workflows/` — Forgejo Actions CI (`ci.yml`, `release.yml`, `version-bump.yml`)

## Commands

Use `bun` for all JavaScript operations, never npm/yarn.

| Step | Command | Time |
|---|---|---|
| Format (before every commit) | `cargo fmt --all` | not measured locally |
| Type check / lint | `cargo check`, `cargo clippy` | not measured locally |
| Backend tests | `cargo test` | not measured locally |
| Frontend | `cd web && bun install && bun run build` | not measured locally |
| E2E | `cd web && bunx playwright test` (smoke only: `bunx playwright test smoke`) | not measured locally |
| Post-deploy smoke | `scripts/smoke-test.sh` | not measured locally |
| CI `Rust build, lint & test` | `.forgejo/workflows/ci.yml` | 21 min without a cargo cache, 18 min with one (runs 597 and 598, 2026-12-25) |
| CI `Rust server tests` | same | 12 min without a cache on a 10 GiB runner (run 598); about 32 min on the smallest one (calculated) |
| CI `Rust gateway & routerd tests` | same, never cached | 10 to 11 min on a 10 GiB runner (runs 597 and 598); about 21 min on the smallest one (calculated) |
| CI `Frontend lint & build` | same | ~1 min |
| CI `E2E tests (Playwright)` | same, after the build jobs | 28 to 38 min (runs 592 and 598) |

Rust builds and tests run in CI or on a build host, not on the shared agent host.

## Merge gate

- Checks on the PR head: `CI / Rust build, lint & test`, `CI / Rust server tests`, `CI / Rust gateway & routerd tests`, `CI / Frontend lint & build`, `CI / E2E tests (Playwright)`. Branch protection does not enforce them; do not merge red.
- Feature and bug-fix PRs carry the Playwright E2E test below, or a `## Why No E2E Test` section.
- PR bodies use non-closing references (`Refs #123`) unless every acceptance criterion, live verification included, is proven.

## Hard rules

### Gateway roadmap constraints

The canonical roadmap is
[`docs/GATEWAY-ARCHITECTURE.md`](docs/GATEWAY-ARCHITECTURE.md), implementing the
decision in [#834](https://git.oklabs.uk/BeFeast/panoptikon/issues/834). Every worker
must preserve these boundaries:

- **Current:** Controller mode and supported MikroTik and pfSense integrations
  remain supported. VyOS was removed by migration 026 and must not be described
  as shipped or supported.
- **Planned:** the primary x86-64 Gateway uses separate unprivileged
  `panoptikon-core` and privileged `panoptikon-routerd` processes; the isolated
  Proxmox Gateway VM is mandatory for development/verification; Panoptikon Edge
  uses OpenWrt `ubus`/UCI with target-specific packaging.
- **Blocked:** do not claim native forwarding, routerd, OpenWrt firmware, or
  commit-confirm is shipped until implementation and the documented packet-path,
  failure, and recovery gates pass.
- Local Core↔routerd transport is a restricted Unix socket; remote transport is
  mTLS. Both use the shared capability/desired-state/transaction contract.
- Commit-confirm and out-of-band recovery are blocking invariants, not optional
  follow-up work.
- Never use the working production router or current Controller-mode LXC 115 for
  Gateway experiments.
- ER605 V1 is sacrificial HIL/recovery hardware only, never the reference
  appliance.
- Do not promise one executable or backend across x86-64 and constrained
  OpenWrt/MIPS-class targets.
- When documenting roadmap work, use **current**, **planned**, and **blocked**
  explicitly and keep shipped behavior separate from accepted direction.

### E2E test requirement

Every PR that implements a **feature** or **bug fix** MUST include:

1. **A Playwright E2E test** that verifies the feature actually works end-to-end
   - Test must be in `web/tests/e2e/`
   - Test must exercise the real UI (not just unit-test a function)
   - Test must fail before the fix and pass after
2. **Save→reload roundtrip** — if the PR touches a settings page, include a test that:
   - Fills the form with values
   - Clicks Save
   - Reloads the page
   - Asserts the values persisted
3. **No test = explicit justification** — if a test is genuinely impossible (e.g., hardware-only integration), the PR description must explain why under a `## Why No E2E Test` section

#### What counts as a valid E2E test

- Uses Playwright (`web/tests/e2e/*.spec.ts`)
- Imports fixtures from `../../e2e/fixtures`
- Logs in via `login(page)` or uses `authenticatedPage` fixture
- Asserts visible UI state (not just API responses)
- Includes a screenshot on key assertions (`page.screenshot(...)`)

#### Examples of PRs that MUST have tests

- New settings page → save/reload roundtrip test
- New dashboard widget → page loads, widget visible, data renders
- Bug fix for persisting a value → test that value persists after reload
- New API endpoint with UI → navigate to page, interact, verify result
- Layout fix → screenshot comparison or element visibility check

#### Examples where tests may be skipped (with justification)

- Pure CI/CD configuration changes
- Documentation-only changes
- Dependency bumps with no behavior change
- Infrastructure scripts that require hardware (e.g., MikroTik physical router)

### Code conventions

- Use `bun` for all JavaScript operations (never npm/yarn)
- `cargo fmt --all` before every commit
- Dark theme — navy/cobalt/cyan operator-console color palette for UI
- shadcn/ui components — no window.alert/confirm/prompt
- Loading states use skeleton components, not spinners

## Repository, CI and deploy

- Canonical repo: <https://git.oklabs.uk/BeFeast/panoptikon> (Forgejo). GitHub is a weekly
  read-only push mirror — never open issues/PRs there and never target it with tooling.
- CI is Forgejo Actions: workflows live in `.forgejo/workflows/` (there is no `.github/`).
  `ci.yml` must keep running on `push` to `main` and on `pull_request`, and must keep the
  Playwright E2E gate and the Caddy integration suite (C-01..C-40, real Caddy 2.11.x) green.
- Runner labels: `ubuntu-latest` is the isolated default (container, **no Docker socket**
  inside the job — start services as background processes, not `docker run`); `heavy` runs
  on the host with Docker available; `ci-interactive` is reserved and must not be used.
- Actions: use full URLs (`https://code.forgejo.org/actions/checkout@v4`); artifacts only via
  the Forgejo forks `https://code.forgejo.org/forgejo/upload-artifact@v4` /
  `download-artifact@v4`; prefer plain shell over third-party GitHub actions.
- Automated PR review comes from the org PR-Agent webhook (nothing to configure here).
  Dependency updates come from org-hosted Renovate (`BeFeast/renovate`), not Dependabot.
- Production deploy: `scripts/deploy-worker.sh` downloads the `panoptikon-server-linux-x86_64`
  artifact of the latest successful `push` run of `ci.yml` on `main` through the Forgejo API
  (read-only `FORGEJO_TOKEN`, see `DEPLOY.md`), verifies sha256 sidecar + metadata, and ships
  it to LXC 115 where it is smoke-tested (`--version`) before the running service is swapped.
  The artifact contract (flat zip: binary, `.sha256`, `deploy-metadata.json`) is enforced —
  change `ci.yml` and the worker together. `scripts/deploy-lxc.sh` is the manual fallback.
- No container image is published any more; `docker-compose.yml` builds from the Dockerfile
  (`docker compose up -d --build`) and is the demo/self-host path only.
- A merged PR is not live until the deploy worker has shipped it to LXC 115. Production deploy is currently on hold; the project area records why and when it resumes.

## Public-repo hygiene

The repository is public (Forgejo, mirrored to GitHub). Commit no secrets, tokens, personal paths, or new internal hostnames and addresses.

## Process

Process, hosts, runtime holds and delivery rules live in the private project area `Dev/Areas/panoptikon/AGENTS.md` of the management vault; it wins on process. Code, comments, commits and PR text in English. `CLAUDE.md` only imports this file.
