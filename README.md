# Ransack

A file search app for Linux that finds files by name, by contents, or both. It does not rely on
pre-generated indexes or databases: every search reads the files as they are at that moment, so
there is nothing to build or keep up to date.

In our tests it is as fast as ripgrep on the Linux kernel and several times faster on large files,
with identical results, and over 10 times faster than grep and 200 times faster than KFind. All
measured on files already in the system's cache.

Ransack is a homage to [Agent Ransack](https://www.mythicsoft.com/agentransack/), a very useful
Windows application by Mythicsoft. It will be maintained until the original author decides to
release their own true version. Ransack is an independent project: it is not affiliated with or
endorsed by Mythicsoft, and it shares no code with Agent Ransack.

![Ransack searching a drive for "invoice": the matching files, one damaged spreadsheet in red, and the matching lines highlighted](docs/screenshot.png)

## Features

### Searching

- **By name and by contents, together.** Fill in either field, or both to narrow the results.
- **Plain text, wildcards, boolean or regular expressions.** Boolean takes `AND`, `OR`, `NOT`,
  parentheses and `"quoted phrases"`.
- **Binary files too**: find the text inside programs and other binaries, or search any file for
  raw bytes, written like `x1BFFDB`.
- **Case-insensitive by default**, set separately for names and contents with the **Aa** buttons.
- **Whole words**: only find the text where no letter, digit or underscore comes right before or
  after it, so `cat` is not found in `concat` or `cats`.
- **Documents and archives.** Reads text files, PDF, DOCX, XLSX, PPTX, ODT, ODS and ODP, and
  optionally searches inside zip, jar, 7z, rar and tar files (plain, gz, xz, bz2 and zst), including archives inside archives.
- **Choose what is read.** Under **Search inside**, tick any of documents, binaries, other files
  and archives. Untick **Other files** to search only office documents and archives.
- **Filters** by size, modified, created and last access dates, owner, group and permissions.
- **Several folders at once.** Folders that overlap are searched once.
- **Search within results**: narrow a search to the selected files, or to the whole result list.
- **Uses every CPU thread**, several of them on a single large file, and only one on hard disks,
  which are slower with many.
- **Pause, resume and stop**, with live statistics while it runs.

### Results

- Columns for name, location, size, hits, type, modified, created and last access.
- A small icon before each name, so folders stand out. When you search by name, the folders whose
  names match are listed too.
- Sort by any column, drag columns to reorder them, and resize them.
- Filter the list by one or more file types.
- A **Hits** panel with the matching lines, highlighted. Right-click a line to copy it. Move
  between the matches with the arrow buttons, or **F3** and **Shift+F3**.
- Files inside archives are listed in blue.
- Unreadable files and folders are listed in red, with the reason.
- Select several files (Ctrl+click, Shift+click, Ctrl+A), open them, explore their folder or
  copy their paths.
- **Export to CSV** from the main menu: the results as listed, in the order shown, for a
  spreadsheet.

![The drop-down on the Type column, with a checkbox for each file type found](docs/filter.png)

### Desktop integration (KDE Plasma)

- **Meta+Shift+F** opens Ransack.
- **Search here with Ransack** in Dolphin's right-click menu.
- Optionally takes KFind's place behind Dolphin's search button (Ctrl+Shift+F).
- Follows your KDE colour scheme, or a light or dark theme of your choice. On GNOME and other
  desktops it follows the desktop's light or dark setting.
- Remembers your settings and recent searches.

## Requirements

A 64-bit Linux desktop (Wayland or X11) from 2022 or newer. That's all: the packages bring
what they need, and the AppImage carries its own libraries.

Optional: KDE Plasma 6 for the Meta+Shift+F hotkey and the Dolphin entry. Without the desktop
file dialog (`xdg-desktop-portal`) you can still type a path into **Look in**.

## Installing

### AppImage

Get `Ransack-<version>-x86_64.AppImage` from the [Releases](../../releases) page, make it
executable and run it:

```sh
chmod +x Ransack-*-x86_64.AppImage
./Ransack-*-x86_64.AppImage
```

On systems without FUSE, run it with `APPIMAGE_EXTRACT_AND_RUN=1`.

From version 1.0.1, **Check for updates** in the main menu fetches the latest release,
checks it against the release's `SHA256SUMS` and puts it in place of the AppImage you started. It
needs `curl` or `wget`. Ransack never looks for updates by itself.

[AppImageUpdate](https://github.com/AppImageCommunity/AppImageUpdate) can update it in place,
downloading only what changed:

```sh
appimageupdatetool -O Ransack-x86_64.AppImage   # -O: keep the same file name
```

The X11 and Wayland libraries it needs are inside, and are used only where the system has none.
OpenGL and glibc come from the system.

On GNOME and other desktops the app runs, but the hotkey and file manager integration are KDE
only. It has been tried on Fedora's GNOME, not on every distribution.

### Fedora

Ransack is packaged for Fedora 43 and newer in a
[COPR repository](https://copr.fedorainfracloud.org/coprs/akurczyn/ransack/), which also brings
its updates through the usual system updates:

```sh
sudo dnf copr enable akurczyn/ransack
sudo dnf install ransack
```

`sudo dnf remove ransack` removes it.

### Debian and Ubuntu

Download the `.deb` file from the latest [release](../../releases/latest) and install it
(Debian 12, Ubuntu 22.04 or newer):

```sh
sudo apt install ./ransack_*_amd64.deb
```

To update, install the newer `.deb` the same way; `sudo apt remove ransack` removes it.

### Arch Linux

Build and install the package with the PKGBUILD in this repository:

```sh
git clone https://github.com/a-kurczyn/ransack.git
cd ransack/packaging/aur
makepkg -sri
```

It builds the latest release from its tagged source; `sudo pacman -Rns ransack` removes it.

The packages add Ransack to the application menu. The Meta+Shift+F hotkey, the Dolphin entry and
taking KFind's place come from `packaging/install.sh`, described below, which uses the AppImage.

### Build and integrate with KDE Plasma

From a copy of this repository, build the AppImage and install it for your user. No root is
needed.

```sh
packaging/build-appimage.sh        # writes dist/Ransack-<version>-x86_64.AppImage
packaging/install.sh               # app, hotkey, Dolphin entry, replaces KFind
```

The app is copied to `~/Applications/Ransack-x86_64.AppImage` and added to the application menu.
If the hotkey does not respond, log out and back in.

```sh
packaging/install.sh --keep-kfind  # leaves Dolphin's search button on KFind
packaging/install.sh --uninstall
```

Building the AppImage needs `podman` and `curl`. It is built in an Ubuntu 22.04 container so that
it runs on older systems, and `appimagetool` is downloaded on first use.

### From source

Needs a current stable Rust toolchain (edition 2024).

```sh
cargo install --path .   # installs ~/.cargo/bin/ransack
```

## Usage

Start `ransack`, or `ransack PATH` to open it on a folder. `PATH` may also be a `file://` URL, or
a file, which means its folder.

1. Type part of a **File name**, some **Containing text**, or both.
2. Choose where to **Look in**: type a path, pick a recent one, or use the folder button.
3. Press **Start** or Enter.

The arrows beside the fields list your recent entries.

### How a search works

A search has up to three parts, and a file is listed only if it passes every part you filled in.

1. **Where.** The folders in **Look in**, with their subfolders when the two-folders button is lit.
   Hidden files are included and symlinks are not followed.
2. **Name.** The **File name** field is checked against each name, before anything is opened.
   A plain name matches any part of it, `*` and `?` make it match the whole name, and boolean or
   regular expression syntax can be chosen under the sliders button. If you only fill in this
   field, Ransack never reads file contents, so it is the fastest kind of search.
3. **Contents.** The **Containing text** field makes Ransack open the files that passed the
   name and the filters, and look inside. This is where the **Search inside** options matter.

The size, date, owner, group and permission filters are checked before a file is opened, so a
file that fails them is never read.

#### What kind of file is it?

For the **Search inside** options, Ransack puts each file in one group. It goes by the file's
extension, upper or lower case, and by a quick look at the start of the file:

| Group | Which files | How they are read |
|-------|-------------|-------------------|
| Documents | `.pdf`, `.docx`, `.docm`, `.xlsx`, `.xlsm`, `.pptx`, `.pptm`, `.odt`, `.ods`, `.odp` | The text is extracted first, then searched |
| Archives | `.zip`, `.jar`, `.tar`, `.tar.gz`, `.tgz`, `.tar.xz`, `.txz`, `.tar.bz2`, `.tbz2`, `.tar.zst`, `.7z`, `.rar`, and the volumes of a split set, such as `.part1.rar`, `.r00` or `name.7z.001` | Opened, and each file inside is searched |
| Binaries | Any other file with a zero byte near its start: programs, libraries, images, audio, video, databases, `.doc` and `.xls` | The printable text inside is searched |
| Other files | Everything else: plain text, source code, logs, markdown, CSV | Searched as text |

A renamed file keeps the group its extension gives it: a PDF called `report.dat` is an ordinary
file, and a `.pdf` that is really something else is read as a PDF and may show as unreadable.

#### Search inside

These four checkboxes sit in the advanced options. They choose which of the groups above are
opened **when you type a Containing text**.

| Option | When it is ticked | When it is not |
|--------|-------------------|----------------|
| **Documents** | PDF and office files are searched through their extracted text | They are skipped |
| **Other files** | Text files and anything not in another group are searched | They are skipped, so the search covers only documents and archives (leave **Archives** and **Documents** ticked) |
| **Binaries** | Files with a zero byte near the start are searched too, which is slower and can match by chance. **Other files** must be ticked as well, since a binary file is one of them | They are skipped |
| **Archives** | Archives are opened. Each member is matched by name and searched for the text | An archive is an ordinary file, read like any other and skipped if it is binary |

How they behave without a **Containing text**:

- **Documents**, **Other files** and **Binaries** do nothing. Every file whose name matches is
  listed, whatever its group.
- **Archives** still matters. When ticked, the **File name** is also matched against the names of
  the files inside archives, and the matches are listed in blue.

A few more details:

- A file inside an archive is never left out by **Other files**: opening the archive means its
  members are searched.
- The archive files themselves are not left out by **Other files** either. With **Archives**
  unticked they are read as plain files, and searched only if they are text or **Binaries** is on.
- A **Hex** search reads files as they are, so **Documents** and **Binaries** do not apply to it.
  **Other files** and **Archives** still do.
- A file that is skipped is still counted in the totals, but nothing is read from it.

#### Examples

The screenshots search a small made-up folder, `/var/tmp/demo`, for the word `invoice`. It holds:

```
projects/   notes.txt  todo.md  billing.py     text files that mention an invoice
            readme.txt                         a text file that does not
office/     Letter to Acme.docx  Contract.pdf  documents that mention one
            Holiday plan.docx  Menu.pdf        documents that do not
backup/     2025-mail.zip                      holds mail-117.txt, which mentions one
programs/   billing-tool                       a binary with the word inside
photos/     IMG_0042.jpg                       an image with the word inside
```

**The defaults** (**Documents** and **Other files** ticked). The three text files and the two
documents are found. The zip, the program and the image are not, because they are not opened.

![Searching for invoice with the defaults: three text files, a Word document and a PDF](docs/inside-default.png)

**With Binaries ticked.** The program and the image are searched too. The zip is a binary as
well, but a zip normally stores its text compressed, so nothing is found in it this way.

![The same search with Binaries on: the program and the image are listed as well](docs/inside-binaries.png)

**With Archives ticked.** The zip is opened, and `mail-117.txt` inside it is listed in blue, with
the archive as its location.

![The same search with Archives on: mail-117.txt, from inside the zip, is listed in blue](docs/inside-archives.png)

**With Other files unticked and Archives ticked.** Only documents and archives are searched, so
the text files are left out. The Word document, the PDF and the file inside the zip remain.

![Other files unticked: only the Word document, the PDF and the file inside the zip are listed](docs/inside-documents-only.png)

**A name search, with Archives ticked.** The field **File name** has `mail` and **Containing text**
is empty, so nothing is read. The zip is listed because of its own name, and `mail-117.txt`
because the zip is opened to look at the names inside it. With **Archives** unticked only the zip
would be listed.

![Searching the name mail with Archives on: the zip and the file inside it](docs/inside-names.png)

**Seeing the matches.** Click a result to see its matching lines in the **Hits** panel. For a
document these are lines of its extracted text. The panel opens scrolled to the first match, even
if it is far to the right, and the arrow buttons (or **F3**) move to the next one.

![The Hits panel for billing.py: both matches highlighted, the current one in orange](docs/inside-hits.png)

### Buttons

| Button | Name | Action |
|:------:|------|--------|
| <img src="docs/buttons/case.png" width="28" height="28" alt="Aa"> | Aa | Lit: case is ignored |
| <img src="docs/buttons/folder.png" width="28" height="28" alt="Folder"> | Folder | Choose a folder. Ctrl+click adds another one |
| <img src="docs/buttons/folders.png" width="28" height="28" alt="Two folders"> | Two folders | Lit: subfolders are searched too |
| <img src="docs/buttons/sliders.png" width="28" height="28" alt="Sliders"> | Sliders | Show or hide the advanced search options |
| <img src="docs/buttons/menu.png" width="28" height="28" alt="Three lines"> | Three lines | Main menu: settings, keyboard shortcuts, search syntax, export results to CSV, check for updates, report a bug, about, quit |

Several folders in **Look in** are separated by `;`.

### Working with results

Click a result to see its matching lines, and double-click it to open it. Right-click for:

- **Open**
- **Explore here...**: opens the file's folder
- **Shell here...**: opens a terminal in that folder (your KDE default terminal, or Konsole)
- **Copy Path** and **Copy file name**
- **Search Within selection**: the next searches look only at the selected files
- **Search Within Result List**: the next searches look only at the files listed

The cross next to **Look in** goes back to searching the folder.

![Three files selected, with the right-click menu open](docs/menu.png)

The arrow on the **Type** header picks which types are shown. This filter is not saved.

| Key | Action |
|-----|--------|
| Up / Down | Move through the results (with Shift, extend the selection) |
| Enter | Open the current result |
| F3 / Shift+F3 | Next / previous match in the Hits panel |
| Ctrl+A | Select all results shown |
| F10 | Open the main menu |
| Ctrl+Q | Quit |

### Search rules

- A **File name** matches any part of the name. With `*` or `?` it must match the whole name.
  Folders are listed when their name matches and the other filters allow it. Not when you also
  search for text, or set a minimum or maximum size, since a folder has neither. Double-click a
  folder to open it. **Explore here** and **Shell here** use the folder it is in.
- **Whole words** treat letters, digits and underscores, in any script, as parts of a word, the
  same as `rg -w`. It applies to each term of a boolean search, and has no meaning for **Hex**. A
  line too long to search in one piece, over 1 GiB, is reported as an error instead.
- A plain or regular expression search stops reading a text file at its first match, so its
  **Hits** stay blank until you click it. Documents, archive members, binaries, UTF-16 files and
  boolean or hex searches are read in full.
- **Containing text** is matched line by line. A boolean expression is judged over the whole
  file, and words side by side mean `AND`. Its operators are written in upper case.
- Text files may be UTF-8, UTF-16 with BOM or Latin-1. Files with a zero byte near the start are
  binary: they are skipped unless **Binaries** is on, and `.doc` and `.xls` are among them. See
  [How a search works](#how-a-search-works) for the four **Search inside** groups.
- With **Binaries** on, the text in binary files is found in runs of at least four printable
  characters, either single-byte or UTF-16LE (common in Windows programs). Results show the byte
  offset. This is slower than searching text files.
- A **Hex** search is `x` followed by byte pairs with no spaces, such as `x1BFFDB`. It reads every file
  as it is, whatever **Binaries** and **Documents** say, and ignores **Aa**. With **Archives** on
  it also reads their members.
- Archives inside archives are opened too, up to 16 deep. An inner archive is unpacked to
  memory, or above 32 MB to a temporary file in `TMPDIR` (or `/var/tmp`), up to the **Unpack limit** (4 GB unless changed). Password-protected files are shown in red. Members have no creation or last access time, so
  those filters leave them out. Zip members have no owner or group either.
- Split archives are read as one: `name.part1.rar`, `.part2.rar`...; `name.rar`, `.r00`...; and
  `name.7z.001`, `name.zip.001`, `name.tar.gz.001`... Results are listed under the first volume,
  and a missing volume shows in red. Sets stored inside another archive and WinZip's `.z01` sets
  are not joined.
- The CSV has a byte order mark, so spreadsheets read accents right. Text that a spreadsheet
  could take for a formula (starting with `=`, `+`, `-` or `@`) is written with a `'` in front.
  A folder has no size in it.
- Hidden files are searched. Symlinks are not followed. `/proc`, `/sys` and `/dev` are skipped
  unless you start inside them.
- Size units are binary (1 KB = 1024 bytes). Both chosen dates are included.
- Last access is only as accurate as the filesystem: Linux by default updates it at most about
  once a day. Ransack avoids changing it on files you own.
- The hard disk check follows the folders you choose, not other disks mounted inside them.
- There is no limit on the number of results. Every one is held in memory, with up to 200
  matching lines each, so a very broad search can use a lot of it.

## Configuration

The sliders button opens the advanced options:

| Option | Values | Default |
|--------|--------|---------|
| File name syntax | Plain and wildcards, boolean, regular expression | Plain |
| Content syntax | Plain, boolean, regular expression, hex | Plain |
| Documents | Search the text of PDF and office files | On |
| Other files | Search text files and anything that is not a document, binary or archive | On |
| Binaries | Find text inside binary files | Off |
| Archives | Open archives, and match names and text inside them | Off |
| Whole words | Only find the text as whole words | Off |
| Minimum and maximum size | A number, in bytes, KB, MB or GB | None |
| Modified, created, last access | From and to dates | None |
| Owner, group | A name or a numeric id | Any |
| Permissions | `644` or `rw-r--r--`: exactly, all of these bits, or any of them | Any |

![The advanced options: name and content syntax, documents, binaries and archives, date ranges, size, owner, group and permissions](docs/advanced.png)

For example, `111` with "any of" finds executable files.

**Settings**, in the main menu, holds what is not about one search:

| Setting | Values | Default |
|---------|--------|---------|
| Theme | Auto (KDE's colours, else the desktop's light or dark setting), light, dark | Auto |
| History length | 0 to 100 recent entries per field | 10 |
| Unpack limit | Largest file unpacked from an archive to be searched (an archive inside an archive, or a file in a solid or split RAR), in KB, MB, GB or TB | 4 GB |

Settings, column order and widths, and recent searches are saved to
`~/.config/ransack/settings.json`. Delete that file to go back to the defaults.

### Languages

Ransack comes in English, Spanish, French, German, Italian, Portuguese,
Russian, Japanese, Chinese and Korean; pick one in Settings. To add another,
copy [`lang/en.lang`](lang/en.lang) to `~/.config/ransack/lang/<code>.lang`
(for example `nl.lang`), set the first line to `# name: <language name>` and
translate the right-hand side of each line. A file there with the code of a
built-in language changes just the lines it contains.

## Contributing

Ideas, suggestions and bug reports are welcome: please open an issue. Pull requests are welcome
too; for anything bigger than a small fix, please open an issue first.

Before sending a change, make sure these pass:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## Support & Donations

Find Ransack useful? If you'd like to support development, feel free to
[buy me a coffee or a slice of pizza](https://paypal.me/akurczyn), we both know how much fuel
they provide! ☕🍕

Ransack is developed with the help of AI coding tools; every change is
reviewed by the maintainer.

## License

Copyright (C) 2026 Alejandro Kurczyn

Ransack is free software: you can redistribute it and/or modify it under the terms of the GNU
General Public License as published by the Free Software Foundation, version 3 of the License
only. See [LICENSE](LICENSE). The libraries and fonts built into it have their own licenses, listed
in [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt).
