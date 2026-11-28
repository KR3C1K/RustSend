# RustSend

This repository is a **fork of [localsend/localsend](https://github.com/localsend/localsend)**.
The protocol implementation (`packages/core`), assets and the rest of the
original application come from the upstream LocalSend project — thank you to
its maintainers and contributors.

RustSend adds an experimental **GUI written entirely in Rust** under
[`support/prototypes/rust_gui/`](support/prototypes/rust_gui/). It uses the
original LocalSend core crate through the local path dependency and the
original LocalSend logo as its icon. It is a prototype, not a replacement for
the official Flutter application.

See [`support/prototypes/rust_gui/README.md`](support/prototypes/rust_gui/README.md)
for build and run instructions.
