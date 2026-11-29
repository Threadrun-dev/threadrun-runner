# Threadrun runner

Site: https://threadrun.dev · Public runner: https://github.com/Threadrun-dev/threadrun-runner

The part of Threadrun that runs on the machine you own: the process inside each sandbox (`apps/sandboxd`), the ACP harness host (`crates/runner`), the shared wire and policy types (`crates/core`), the SSH installer and the Docker images it runs.

Threadrun is a desktop app and self-hosted runner for coding agents. The runner clones a repository, starts an agent in a Docker container, enforces the control plane's policy, checkpoints the workspace, and pushes the branch it produced. The commercial desktop app, team web app, analytics, factories, loops and license issuer stay in the private control plane; this repository is the code that executes on your server.

## Build

```sh
cargo build --locked --release -p threadrun-sandboxd -p threadrun-runner
```

The images are built from `docker/Dockerfile`:

```sh
docker build -f docker/Dockerfile --target sandbox -t threadrun-sandbox:local .
docker build -f docker/Dockerfile --target server -t threadrun-server:local .
```

## Test

```sh
cargo test --workspace --locked
```

The sandbox tests drive the `fake-agent` binary; no paid model is called.

## Security boundary

- A sandbox is a Docker container sharing the host kernel; it is not a virtual machine.
- Network egress leaves through the control plane's allowlist proxy.
- The workspace, thread logs and checkpoints stay on the runner you choose.
- The control plane holds the storage key and the audit hash chain; this repository never phones home.
- The browser tool is a real Chromium on a virtual display, reachable through a signed live view.

See `docs/internal/open-core-audit.md` for the exact boundary and the files that remain private, and `SECURITY.md`, `TRADEMARKS.md`, `docs/architecture.md` and `docs/provenance.md` for the security, trademark, architecture and build-verification terms.

## License

Apache-2.0. The Threadrun name and logo belong to the Threadrun project.
