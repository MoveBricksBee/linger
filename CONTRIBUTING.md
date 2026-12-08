# Contributing to Linger

Fork the repository on GitHub. Start each change from the current upstream `main`, commit it on a feature branch and push the branch to your fork. Open a pull request with the original repository's `main` as the base and your fork's feature branch as the head. Maintainers can use a feature branch in the upstream repository. Pull requests require CI and are squash-merged into `main`.

Use the prerequisites and build steps in the [README](README.md#run-from-source). Run the checks affected by your change. These checks work from a clean checkout:

```sh
node tools/frontend-runtime-smoke.cjs
cargo check --locked --features standalone --manifest-path src-tauri/Cargo.toml
```

Run `cargo tauri dev --features standalone` from `src-tauri/` to exercise local MCP with a fresh profile.

For changes to the self-hosted relay, run `node --test relay/linger-relay.test.mjs`. Use synthetic conversation data in tests and reports. Keep production configuration and signing credentials in the deployment environment.

Maintainers can run **Build standalone desktop packages** from the release commit on `main`. The workflow produces unsigned Windows and macOS installers. Download the artifacts, verify them, and attach them to the GitHub Release for the matching version tag.
