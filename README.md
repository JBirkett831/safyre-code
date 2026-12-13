# Safyre Code

A drop-style code editor for Safyre OS (Rust, GTK4). MIT licensed.

## Crate versions

`gtk4` 0.11 (`v4_14`), `sourceview5` 0.11, `vte4` 0.10 (`v0_76`: needs VTE 0.76+, Fedora has 0.84), `webkit6` 0.6 (`v2_52`).
All four resolve to a single `gtk4` / `glib` (`cargo tree -d` shows no duplicate `gtk4` or `glib`).

## Editor colour schemes

GtkSourceView schemes are one per id, so there are two files in `data/`:
`safyre-code.xml` (id `safyre`, light) and `safyre-code-dark.xml` (id `safyre-dark`).
They are embedded in the binary and written to `~/.cache/safyre-code/styles/` at
startup, which is added to the StyleSchemeManager search path.

## Build

    CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=2 cargo build

## Language servers (optional)

If one of these is installed (here, or on the server for a server project),
Safyre Code starts it for the project and shows errors/warnings, hover text and
suggestions: `typescript-language-server` (JS/TS), `pylsp` or
`pyright-langserver` (Python), `vscode-{html,css,json}-language-server`.
None installed: nothing is shown.

For checks without a real server, debug builds honour
`SAFYRE_CODE_LSP_OVERRIDE="python3 tests/fixtures/fake_lsp.py"` (a stand-in
server that flags `oops` as an error and `hmm` as a warning). Release builds
ignore it.
