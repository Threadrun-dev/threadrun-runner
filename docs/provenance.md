# Build provenance

Every release publishes what it was built from:

- the Git tag and commit;
- `Cargo.lock` from that commit;
- SHA-256 sums of the binaries and the sandbox/server tarballs;
- the image names, version tags and `sha256` digests for the sandbox and server images.

## Verify a binary

```sh
git checkout <tag>
cargo build --locked --release -p threadrun-sandboxd -p threadrun-runner
sha256sum target/release/threadrun-sandboxd target/release/threadrun-runner
```

Compare with the release's `SHA256SUMS`. A rebuild on another machine is not promised to be bit-for-bit identical
(compiler, linker and build path differ), so a mismatch is not by itself evidence of tampering. The published binary
sums and image digests are what the app verifies.

## Verify an image

```sh
docker buildx imagetools inspect ghcr.io/threadrun-dev/threadrun-sandbox:<version>
docker buildx imagetools inspect ghcr.io/threadrun-dev/threadrun-server:<version>
```

The `Digest:` line is the immutable image manifest. The app pins these images by version. Base images and their tags
are listed in `docker/Dockerfile`.

## Reproducible inputs

- Rust toolchain: stable, as used by the release workflow in the private repository; `Cargo.lock` is authoritative.
- Node, Python and system packages: pinned in `docker/Dockerfile` where upstream provides a version.
- Browser: Playwright version and pinned Chromium revision in the `toolchain-browser` stage.
