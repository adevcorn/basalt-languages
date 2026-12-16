# basalt-plugin-parser-go

Basalt syntax parser plugin for Go (`.go`) files.

Provides tree-sitter-based syntax highlighting, semantic retrieval chunks, and
call-site extraction for Go source files via the Basalt parser plugin ABI
(`basalt_lang`, `basalt_parse`, `basalt_retrieval_chunks`,
`basalt_retrieval_chunks_v2`, `basalt_call_sites`).

## Building from source

```bash
rustup target add wasm32-wasip1
export CC_wasm32_wasip1=/path/to/clang
export AR_wasm32_wasip1=/path/to/llvm-ar
export CFLAGS_wasm32_wasip1="--sysroot=/path/to/wasi-sysroot -include wasi_dup_stub.h"
cargo build --release --target wasm32-wasip1
cp target/wasm32-wasip1/release/basalt_plugin_parser_go.wasm ~/.config/basalt/parsers/go.wasm
```

Or via the monorepo build script:

```bash
./scripts/build-wasm.sh -p basalt-plugin-parser-go
```
