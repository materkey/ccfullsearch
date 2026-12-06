# Contributing to ccfullsearch

Thanks for your interest in `ccs`. This project is maintained in spare time; the
goal of this guide is to make PRs easier to review and safer to merge.

## Required local check

Before opening a PR, run:

```bash
make check
```

## Tests and fixtures

Please add or update tests for behavior changes.

## AI-assisted contributions

AI-assisted development is welcome — this project is itself an AI-tooling
project, and I use AI assistants on it daily. There are still clear
expectations for AI-assisted PRs.

- Contributors must review their own code before submitting, whether written
  by AI or not.

**What I will not accept:**

- Unreviewed AI output dumped for the maintainer to fix.
- Code without tests or with failing tests / linter.
- Changes that ignore project conventions after being pointed to them.
- PRs that do not respond to review feedback.

## Documentation

Update `README.md` when user-facing behavior changes (new CLI flags, new
session locations, new keys, new install instructions). Details live in
`docs/tui.md`, `docs/cli.md` and `docs/remote-hosts.md`.

Update `CLAUDE.md` when internal architecture changes (new module, new data
flow, new error model). It is the source of truth for contributors and for
AI assistants used on the project.

## Development

```bash
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
```

## Release

`.claude/skills/release-ccs/SKILL.md` has the full flow.

1. Bump `version` in `Cargo.toml` and run `cargo check` so `Cargo.lock` follows.
2. Update `CHANGELOG.md`.
3. Commit and push to `main`, then wait for green CI. A tag starts the release build, so never tag before that.
4. Tag and push:

   ```bash
   git tag v<VERSION>
   git push origin v<VERSION>
   ```

   The tag push triggers cargo-dist, which builds release archives, shell installers, checksums, a GitHub Release, and the Homebrew formula in `materkey/homebrew-apps`; the custom publish job `publish-homebrew-ccs.yml` mirrors the same formula to the legacy tap `materkey/homebrew-ccs`.

5. When the Release workflow has finished, publish to crates.io. The workflow's `release: published` trigger does not fire for a release created by cargo-dist, so dispatch it by hand:

   ```bash
   gh workflow run publish-crates.yml --repo materkey/ccfullsearch -f tag=v<VERSION>
   ```
