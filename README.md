# design

A small Rust + Ratatui picker for [VoltAgent/awesome-design-md](https://github.com/VoltAgent/awesome-design-md). Browse, search, and preview a design system, then save it as **`DESIGN.md` in the directory where you launched `design`**.

## Install

Requires Rust 1.88 or later, Cargo, and [mise](https://mise.jdx.dev/).

```sh
# From this repository:
mise run deploy

# Then, in any project:
cd /path/to/your/project
design
```

`mise run build` builds the release binary. `mise run deploy` builds it and atomically copies it to `bin/design`, without installing anything in Cargo's bin directory.

Add this repository's absolute `bin` directory to your `PATH` to use `design` from any project, or invoke `bin/design` by its absolute path.

For development, use `cargo run`. To run from another directory without installing, use the absolute path to `target/debug/design` or `target/release/design` after building. The working directory, not the source repository, determines the destination.

## Picker

| Key | Action |
| --- | --- |
| `Tab` / `Shift-Tab` or `←` / `→` | Switch focus between designs and preview |
| `j` / `k` (or `↓` / `↑`) | Move down / up in the focused pane |
| Mouse wheel | Scroll the focused pane (regardless of pointer position) |
| `/` | Search names (case-insensitive substring) |
| `Ctrl-U` while searching | Clear the search |
| `Enter` / `Esc` while searching | Return to browsing, keeping the filter |
| `Ctrl-d` / `Ctrl-u` while browsing | Scroll the preview down / up half a screen |
| `Ctrl-f` / `Ctrl-b` while browsing | Scroll the preview down / up a full screen |
| `Ctrl-e` / `Ctrl-y` while browsing | Scroll the preview down / up one line |
| `gg` / `G` while browsing | First / last design |
| `Enter` while browsing | Install the previewed design and exit |
| `r` | Reindex now and retry a failed preview |
| `q` / `Esc` while browsing, or `Ctrl-C` anywhere | Quit without installing |

The focused pane has a cyan border. Switching panes while searching returns to browsing, keeping the filter. Preview scrolling keeps the selected design unchanged; screen-sized steps adapt to the terminal height. Search accepts ordinary text, so Vim navigation applies only while browsing.

An existing `DESIGN.md` requires confirmation (`y`); any other key cancels replacement. Symlinks and directories are never replaced. Writes are staged in the destination directory and published atomically. A new file appearing during installation is not silently overwritten.

Downloads run off the UI thread. The picker remains responsive during network requests, including when refreshing a cached catalogue.

## Non-interactive use

```sh
design --list                   # Names only on stdout; status on stderr
design anthropic                # Download or use cache and install
design anthropic --force        # Explicitly replace an existing file
design --refresh                # Reindex now, then browse
design --refresh --list          # Reindex and print the latest names
design anthropic --refresh      # Reindex before selecting by name
design --help
```

Without a terminal, supply a name or `--list`. Unknown names and failed installations return a nonzero exit status. A failed refresh can still succeed using the cached index, with a warning on stderr or in the picker.

## Caching and reindexing

- **Catalogue:** persisted for 24 hours. When expired, it is revalidated against GitHub's recursive repository tree. Newly added files appear automatically on the next reindex; removed files disappear. The index follows actual `design-md/*/DESIGN.md` files, rather than potentially external README links.
- **Manual reindex:** `r` or `--refresh` checks immediately, even inside the 24-hour window. Conditional requests use GitHub's ETag, avoiding a full index download when nothing changed.
- **Documents:** downloaded on demand when previewed or installed, and stored by their Git blob hash. Unchanged designs are reused across catalogue revisions; modified designs get a new cache entry. Downloads are pinned to the indexed repository snapshot.
- **Offline:** the cached catalogue is shown immediately in the picker, even while revalidating. If GitHub is unavailable, the last valid index is retained. Previously previewed/downloaded designs can be installed offline; uncached designs still need the network. Failed refreshes do not extend the cache's freshness period.
- **Recovery:** missing or invalid indexes are rebuilt. Cache writes are atomic; failures do not prevent a successful download from being installed. This first version retains old document versions; delete the cache directory to reclaim space or start fresh.

Cache location follows XDG conventions on all platforms, **including macOS**:

- If `XDG_CACHE_HOME` is an absolute path: `$XDG_CACHE_HOME/design-tui/v1/`.
- Otherwise (unset, empty, or relative): `~/.cache/design-tui/v1/`.

The app does not use macOS's native cache directory. If neither an absolute XDG override nor a home directory is available, caching is disabled; downloads and installation can still work. Existing caches from older locations are not automatically read or migrated.

GitHub's unauthenticated API limit can apply when reindexing repeatedly. Optionally set `GITHUB_TOKEN` to increase the limit. The token is sent only to the GitHub API, not to the raw document host, and is never stored in the cache. HTTP requests time out after 20 seconds (5 seconds to connect).

## File contents and licensing

Documents are copied **verbatim**, including their front matter, attribution, license notices, and line endings. The output filename is `DESIGN.md`, matching the upstream convention.

This tool is MIT licensed. The downloaded design documents retain their own upstream license terms; the tool's license does not relicense them. Consult each document and [upstream](https://github.com/VoltAgent/awesome-design-md) before using or redistributing a design.

## Check the code

```sh
cargo fmt --check
cargo test --locked
cargo clippy --all-targets --all-features -- -D warnings
cargo build --release --locked
```

Tests cover catalogue parsing, conditional reindexing/new designs, cache expiry and offline fallback, reuse across revisions, HTTP failures, exact-byte copies, overwrite and symlink protection, search/navigation, rendering, and CLI validation.
