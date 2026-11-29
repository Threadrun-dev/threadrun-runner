# Architecture and the open-core boundary

Threadrun has two halves:

- **The runner** is the code on the machine the operator owns. It includes the Docker sandbox, the ACP harness host,
  the shared wire/policy types, the SSH installer and the images. It is public at
  https://github.com/Threadrun-dev/threadrun-runner under Apache-2.0.
- **The control plane** is the commercial product around it: the desktop app, the team web app, multi-stage
  factories, loops, analytics, review, licensed controls and the license issuer.

## Flow of one turn

1. The control plane creates a thread, clones the repository into a sandbox and starts the runner.
2. The runner starts the selected ACP harness with only that thread's logins, applies the policy it was given and
   maps ACP session updates to `Event`s.
3. The sandbox reaches model and tool endpoints only through the control plane's allowlist proxy.
4. The runner checkpoints the workspace before a turn, before a permitted tool and after each finished edit or
   command. A crash restores the last checkpoint and resumes at most twice.
5. The control plane stores the events as a hash chain, exposes them in the app and writes the audit and analytics.

## Trust boundaries

- The sandbox is a container sharing the host kernel. It is not a virtual machine.
- The control plane holds the storage key and the audit hash chain. The runner never phones home.
- The live browser is Chromium on the sandbox's virtual display, reached through a signed per-thread view. A person
  can take over; the browser's traffic still obeys the thread's egress policy.
- The public runner builds from `Cargo.lock`. The private control plane pins the published image tags.

## Keeping the public runner current

`scripts/publish-runner.sh` copies the public whitelist from this repository into
https://github.com/Threadrun-dev/threadrun-runner, generates its workspace `Cargo.toml`, README, security and
provenance files from `scripts/runner-repo/`, and pushes only when something changed. The release script runs it when
runner code changed. The public repository is an audit preview: it contains no standalone control plane yet.
