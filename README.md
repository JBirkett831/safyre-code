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

## What it is

Safyre Code is a code editor for websites, server work and Discord bots. A
project is a folder on this computer or on a server you reach over SSH. You get
a file list, tabbed editing with colours, a terminal, an AI panel, a ▶ Run button
and a ⟳ Preview window that reloads when you save. Files save by themselves about a second after
you stop typing. If a file changes outside (say an AI edits it), the changed
lines glow briefly; if both you and something else changed it, a bar asks which
version to keep, and nothing is overwritten on its own.

## The window

The window sits inside a drop, the same shape as the meniscus start drop. The
open files are beads along the top bar, and the panes (files, code, terminal
and AI) are rounded panes inside the drop's edge. When the window gets small,
the panes shrink in order (files, then terminal, then AI) until only the code
pane and the AI bead are left.

## The AI panel

The AI panel runs an AI tool in a terminal for the project. It works with any
tool that is installed where the project lives, on this computer or on the
server. The panel's header menu picks the tool for that project, and the
header shows which one it is. Safyre Code looks for these, in this order:

- Claude Code (`claude`)
- Codex (`codex`)
- Gemini CLI (`gemini`)
- Aider (`aider`)
- opencode (`opencode`)
- Ollama (`ollama run <model>`)
- Other…, a command you type yourself

If the chosen tool is not installed, the panel offers Install for the tools
that have an official install command. The command is shown first, and nothing
runs until you press Install. Tools without one get no Install button. If none
of the tools is found (and you have not chosen one), there is no AI panel.

Projects on a server that were opened with the earlier version may still have
an old Claude session running in tmux, named `safyre-claude-<id>`. The new
panel starts `safyre-ai-<id>` instead. Safyre Code leaves the old one alone;
close it yourself with `tmux kill-session -t safyre-claude-<id>`.

The − button minimizes the panel to a bead on the right edge. The bead pulses
while the AI is printing. Click the bead, or press Super+L, to bring the panel
back. Super+L also hides the panel when it is open.

## Build and run

    CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=2 cargo build
    CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=2 cargo run

Needs `gtksourceview5`, `vte291-gtk4`, `webkitgtk6.0`, `openssh-clients` and
`git` on Fedora. Install `data/org.safyre.Code.desktop` and `data/safyre-code.svg`
(as the `safyre-code` icon) for the app menu.

## Where things are kept

- `~/.local/share/safyre-code/projects.json`: the recent projects.
- `~/.local/share/safyre-code/recovery/<server or "local">/<full path>`: text
  you typed that is not saved yet (for example when a server dropped off).
- `$XDG_RUNTIME_DIR/safyre-code/`: shared SSH connections, one per server.
- No passwords or keys are stored. The first time you connect to a server it
  opens a terminal so you can answer SSH's questions yourself.

## Server projects

Files are read and written over one shared SSH connection per server, so after
the first sign-in nothing asks again. Saves are safe (written to a temporary
file, then swapped in) and keep the file's permissions. ▶ Run and the server's
AI run inside `tmux` on the server, in sessions named `safyre-run-<id>` and
`safyre-ai-<id>`, so they keep going when you close the project window; open
the project again and they are still there with their output. Stop ends the Run
session. A file you can't write shows as read-only.

## Notes

- `typescript-language-server` may use a project's own
  `node_modules/typescript` if it has one (parked: not set up by Safyre Code).
- Real language servers are optional; see above.
