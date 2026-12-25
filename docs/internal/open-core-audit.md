# Open-core boundary audit

The goal is a public, auditable runner that a security team can read while the commercial control plane stays
separate. This is an inventory, not a promise of a release date.

## What belongs in a public runner repository

| Path | Why it is auditable |
|---|---|
| `apps/sandboxd/` | The process inside each sandbox: dials out, clones, runs the ACP harness, checkpoints, commits, pushes. |
| `crates/runner/` | ACP JSON-RPC client, event mapping, usage/cost parsing, subagent links, browser MCP wiring. |
| `crates/harness/` | The built-in Rust agent: OpenAI-compatible model calls, built-in tools, MCP clients, ACP server. The default harness; no vendor keys. |
| `crates/core/` | Wire types (including the teammate workspace, run-ledger and Org Chart Blueprint schema/validator), policy checks, security rules, license types. Split the license verifier into a public verifier if the signing keys stay vendor-side. |
| `deploy/install.sh`, `deploy/probe.sh`, `deploy/uninstall.sh`, `deploy/tidy.sh`, `deploy/repair.sh` | What an operator actually runs on a VPS over SSH. |
| `docker/Dockerfile` (sandbox, server, toolchain targets) | The exact images and their build inputs. |
| `docker/browser/` | The Playwright MCP server and live view. |
| `docker/runtime.yaml`, `docker/compose.yaml` (runner parts) | Container, network and volume boundaries. |
| `apps/server/src/sandbox.rs`, `governance.rs`, `browser.rs`, `toolchain.rs`, `keys.rs`, `store.rs` | Docker provisioning, egress proxy, live-view signing, toolchain cache, storage key, SQLite schema. |
| `deploy/phone.sh`, `apps/server/src/phone.rs` (runner-facing parts) | Optional public surface on the server. |

## What stays in the control plane

| Path | Reason |
|---|---|
| `apps/desktop/` | Commercial desktop UI and update channel. |
| `apps/server/src/team.rs`, `web.rs`, `web/`, `phone.html`, `analytics.rs`, `review.rs`, `factory.rs`, `loops.rs`, `license.rs`, `sso.rs`, `saml.rs`, `scim.rs`, `siem.rs` | Team web app, analytics, run optimiser, factory orchestration and licensed enterprise controls. |
| `apps/license-admin/` | Vendor-side key issuer and private vault. |
| `site/`, `marketing/` | Website and launch assets. |

## Decoupling work before publishing

1. **License verifier:** `crates/core/src/license.rs` and `apps/server/src/license.rs` embed vendor public keys. Keep the
   public verifier and document the key format; the issuer stays private. No caller may phone home.
2. **Telemetry and endpoints:** the runner only dials the control plane the operator configures and the model/MCP
   endpoints the policy allows. Confirm no fixed vendor endpoint remains in `crates/runner`, `apps/sandboxd` or
   `deploy/`.
3. **Web/team surface:** `apps/server` currently contains both the runner API and the team web app. Split the router
   so the public crate can run without `team.rs`, `web.rs`, `review.rs` and `analytics.rs`.
4. **Build metadata:** the server image reports `CARGO_PKG_VERSION`; keep that. Remove any vendor-only build flags
   from the public Docker targets.
5. **Test fixtures:** the fake agent and ignored Docker tests are safe to publish; keep paid-model tests out of CI.

## Hard boundaries to keep visible

Sandboxes are containers sharing the host kernel. The egress proxy is the only path out. The control plane holds the
storage key and the audit hash chain. The runner is self-hosted; there is no Threadrun account or cloud copy of work.
