# basalt-plugin-lsp-gopls

Basalt plugin: gopls LSP bridge — diagnostics and hover for Go modules.

## Installation

Install via the Basalt plugin registry, or download the latest `.wasm` from
[Releases](https://github.com/adevcorn/basalt-languages/releases) and place it in
`~/.config/basalt/plugins/`.

## Building from source

```bash
rustup target add wasm32-unknown-unknown
cargo build --target wasm32-unknown-unknown --release
cp target/wasm32-unknown-unknown/release/lsp_gopls.wasm ~/.config/basalt/plugins/
```
