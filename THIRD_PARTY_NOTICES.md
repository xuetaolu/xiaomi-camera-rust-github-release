# Third-party components

This repository contains the application source and Rust dependency declarations. It does not include MPV or FFmpeg binaries.

## MPV runtime

At runtime the application launches `tools/mpv/mpv.exe` as a separate process and communicates with it through a local Windows named pipe. MPV is a separate project; its license and the licenses of the libraries in a particular Windows build depend on that build's configuration. The user obtains and installs the runtime separately. The [MPV installation page](https://mpv.io/installation/) links Windows build providers and notes which builds are third-party. Keep the downloaded archive's license files and follow the provider's redistribution terms. Do not copy the development machine's MPV binary into a release without reviewing its exact license and corresponding-source obligations.

## Rust dependencies

Direct Rust dependencies and the full resolved dependency graph are recorded in `Cargo.toml` and `Cargo.lock`. Each dependency remains subject to its own license. The MIT license in `LICENSE` applies to this project's source files; it does not replace third-party dependency or MPV licenses. If distributing a prebuilt executable, include a license inventory generated from the exact locked dependency graph and check the obligations of the actual MPV runtime used.
