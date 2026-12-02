# Contributing

Thanks for helping improve the player. The project currently targets Windows x64 and reads local MP4 recordings in the documented XiaomiCamera/CH0/CH1 directory layout.

## Before opening an issue or pull request

- Do not attach camera footage, unredacted screenshots, local `config.json`, `.cache/` files, playback state, account information, or absolute paths.
- For playback reports, include Windows build, CPU/GPU and driver, MPV version, channel count, codec/resolution/frame rate if known, selected playback rate, and exact reproduction steps.
- Keep changes focused and describe user-visible behavior and any compatibility impact.

## Local checks

Run these from the repository root in a Windows x64 MSVC developer environment:

```powershell
cargo fmt --all -- --check
cargo clippy --locked --all-targets --target x86_64-pc-windows-msvc -- -D warnings
cargo test --locked --all-targets --target x86_64-pc-windows-msvc
cargo build --locked --release --target x86_64-pc-windows-msvc
```

To build the application in its default `target/updated/` location, run `scripts/build.ps1` or launch `start.bat`. Run `scripts/clean.ps1` to remove all project build artifacts under `target/`; this keeps local configuration, playback state, recordings, and MPV files intact.

MPV is not required to compile or run the Rust unit tests, but it is required to use the application. Do not commit MPV binaries, camera videos, local configuration, or cache files.
