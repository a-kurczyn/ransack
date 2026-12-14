# Ransack

Finds files by name, by contents, or both.

## Search rules

- **File name**: matches part of the name. With `*` or `?` it must match the whole name.
  `.*` switches to a regular expression.
- **Containing text**: a literal string, or a regular expression with `.*`. Matched line by line.
- **Aa** lit means the match is case sensitive.
- Text files (UTF-8, UTF-16 with BOM, Latin-1), PDF, DOCX, XLSX, PPTX, ODT, ODS and ODP are
  searched. Other binary files are skipped, including legacy `.doc` and `.xls`.
- **Archives** also searches inside zip, jar, tar, tar.gz and tgz, one level deep.
- Size units are binary (1 KB = 1024 bytes). Both chosen dates are included.
- Hidden files are searched. Symlinks are not followed. `/proc`, `/sys` and `/dev` are skipped
  unless you start inside them.
- A run stops at 100,000 results.

Double-click a result (or press Enter) to open it. Right-click for more actions.

## Building

```sh
cargo test
cargo run --release -- /some/folder

# AppImage in dist/ (glibc 2.35+), built in an Ubuntu 22.04 container.
# Needs podman and curl; downloads appimagetool on first use.
packaging/build-appimage.sh
```
