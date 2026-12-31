> [!IMPORTANT]
> Remove this line to confirm you've reviewed this PR before submitting.

# zee

zee is an engineering environment built on [Zed](https://zed.dev). It adds workbenches for mechanical and electrical CAD, and for circuits, mechanisms, control systems, wings, propellers, and heat, beside Zed's code editor. Agents can use the workbenches too.

## Run zee

zee runs on Macs with Apple silicon. There is no download yet, so you build it yourself.

You need:

- [rustup](https://www.rust-lang.org/tools/install), which installs the right version of Rust by itself
- The Xcode Command Line Tools: `xcode-select --install`
- CMake: `brew install cmake`
- About 60 GB of free disk space
- Optional: [KiCad 10](https://www.kicad.org/download/), for its libraries of electronic parts

In the folder of this repository, run:

```sh
script/zee run path/to/your/project
```

This builds zee and its engines, downloads SolidCraft, and opens your project folder. The first time takes a while: zee alone needs about 8 minutes on an M1, and the engines come on top. After that, the same command only rebuilds what changed.

When zee opens:

1. Trust the project if zee asks. The engines do not start before that.
2. Click **+** beside the tabs and choose a workbench.
3. Open a design, or choose **New Design…**.

zee keeps its settings in `target/zee-profile`, so an installed Zed is not affected. Do not delete that folder if you want to keep them.

More to read:

- [Development guide](./spec/docs/development.md): build, test, and add a workbench
- [Agents](./spec/docs/agent-server.md): connect Claude Code or Codex from a terminal, and add your own tools
- [Requirements](./spec/docs/requirements.xml): what works and what is planned

The rest of this page is from Zed.

---

# Zed

[![Zed](https://img.shields.io/endpoint?url=https://raw.githubusercontent.com/zed-industries/zed/main/assets/badge/v0.json)](https://zed.dev)
[![CI](https://github.com/zed-industries/zed/actions/workflows/run_tests.yml/badge.svg)](https://github.com/zed-industries/zed/actions/workflows/run_tests.yml)

Welcome to Zed, a high-performance, multiplayer code editor from the creators of [Atom](https://github.com/atom/atom) and [Tree-sitter](https://github.com/tree-sitter/tree-sitter).

![Zed screenshot](./assets/readme/screenshot.png)

---

### Installation

On macOS, Linux, and Windows you can [download Zed directly](https://zed.dev/download) or install Zed via your local package manager ([macOS](https://zed.dev/docs/installation#macos)/[Linux](https://zed.dev/docs/linux#installing-via-a-package-manager)/[Windows](https://zed.dev/docs/windows#package-managers)).

Other platforms are not yet available:

- Web ([tracking discussion](https://github.com/zed-industries/zed/discussions/26195))

### Developing Zed

- [Building Zed for macOS](./docs/src/development/macos.md)
- [Building Zed for Linux](./docs/src/development/linux.md)
- [Building Zed for Windows](./docs/src/development/windows.md)

### Contributing

See [CONTRIBUTING.md](./CONTRIBUTING.md) for ways you can contribute to Zed.

Also... we're hiring! Check out our [jobs](https://zed.dev/jobs) page for open roles.

### Licensing

Zed source code is licensed primarily under GPL-3.0-or-later, with Apache-2.0 components where marked.

License information for third party dependencies must be correctly provided for CI to pass.

We use [`cargo-about`](https://github.com/EmbarkStudios/cargo-about) to automatically comply with open source licenses. If CI is failing, check the following:

- Is it showing a `no license specified` error for a crate you've created? If so, add `publish = false` under `[package]` in your crate's Cargo.toml.
- Is the error `failed to satisfy license requirements` for a dependency? If so, first determine what license the project has and whether this system is sufficient to comply with this license's requirements. If you're unsure, ask a lawyer. Once you've verified that this system is acceptable add the license's SPDX identifier to the `accepted` array in `script/licenses/zed-licenses.toml`.
- Is `cargo-about` unable to find the license for a dependency? If so, add a clarification field at the end of `script/licenses/zed-licenses.toml`, as specified in the [cargo-about book](https://embarkstudios.github.io/cargo-about/cli/generate/config.html#crate-configuration).

## Sponsorship

Zed is developed by **Zed Industries, Inc.**, a for-profit company.

If you’d like to financially support the project, you can do so via GitHub Sponsors.
Sponsorships go directly to Zed Industries and are used as general company revenue.
There are no perks or entitlements associated with sponsorship.
