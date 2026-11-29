# Security policy

## Reporting

Report a vulnerability privately to `contact@growth-connections.com`. Do not open a public issue. Include the affected
commit, a reproduction and the impact. We aim to acknowledge within two business days.

## Scope

This repository contains the code that runs on the operator's machine: `apps/sandboxd`, `crates/runner`, `crates/core`,
`deploy/` and `docker/`. The desktop app, team web app, analytics, factories, loops, licensed controls and license
issuer are maintained privately.

The runner does not phone home and has no Threadrun account. The control plane the operator configures is the only
service it dials; sandboxes reach model and tool endpoints only through the control plane's egress proxy.

## What the runner enforces

- One Docker container per thread, a clone and branch per thread, and a read-only cache for toolchains.
- Network egress through the control plane's allowlist proxy.
- Workspace checkpoints before a turn, before a permitted tool and after each finished edit or command.
- A hash-chained event log, stored by the control plane and verifiable/exportable from the app.

## What it does not enforce

- Containers share the host kernel; a sandbox is not a virtual machine.
- Tool approvals depend on the harness asking for permission. The sandbox and proxy limits apply regardless.
- A person with direct database access can rewrite the whole hash chain; verification detects edits, it does not
  prevent them.

## Supported versions

Security fixes land on the latest release. The runner is built from the tagged source and the images published for
that release; use the SHA-256 files and image digests listed with the release.

## Build verification

`Cargo.lock` pins every Rust dependency. Build from the tag with `--locked`, and compare the SHA-256 of the binaries
with the release's published sums. The Docker images are published with immutable version tags; `docker buildx
imagetools inspect` prints their digests. The build host and base-image tags are listed in `docker/Dockerfile` and
`docs/provenance.md`.
