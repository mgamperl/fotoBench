# fotoBench

> ⚠️ **Experimental software – use at your own risk.**
>
> This is a personal hobby project in an early, experimental state. It copies, renames,
> moves and deletes photo files, writes metadata sidecars and creates backups. Bugs can
> cause **data loss**, corrupt metadata or incomplete backups.
>
> * The software is provided **"as is", without warranty of any kind**, express or implied,
>   including but not limited to merchantability, fitness for a particular purpose and
>   non-infringement.
> * The author accepts **no liability** for any damage or loss of any kind – in particular
>   lost or damaged photos, metadata, catalogs or backups – arising from the use of this
>   software, to the extent permitted by law.
> * **No obligations:** there is no support, no maintenance, no guaranteed updates, no
>   response to issues or pull requests and no promise that anything keeps working.
>   The project may change incompatibly or disappear at any time.
> * Always keep **independent backups** of your photos made with other tools, and test the
>   programs on copies before pointing them at your real library.

A small photo toolset for Windows, written in Rust with [egui](https://github.com/emilk/egui):
import photos from SD cards, back up the catalog, browse, compare and rate photos, and view
them quickly.

**Languages: English and German.** All three programs and their built-in help are fully
available in English and German. By default they follow the Windows display language (German
on a German Windows, English everywhere else). The choice "Sprache / Language" is shared by all
three programs and applies immediately:

* fotoLib: ⚙ Settings → General
* fotoSync: tray icon → Settings… → General
* fotoViewer: Settings menu in the top bar

## Programs

| Program | What it does |
|---|---|
| **fotoSync** (`fotosync.exe`) | Background service with a tray icon. Detects SD cards, copies new photos into the catalog (verified with BLAKE3 before anything is deleted from the card), backs up the catalog to external drives and precomputes checksums for duplicate detection. |
| **fotoLib** (`fotolib.exe`) | Library browser: gallery, single view and side-by-side compare, star ratings, pick/reject, color labels, keywords, albums (static and dynamic), face recognition and people, duplicates, reorganizing folders, image quality and series detection, filters on EXIF data, album export. |
| **fotoViewer** (`fotoviewer.exe`) | Fast image viewer that can be registered as the Windows photo viewer; rating, crop, rotate, flip, print. |
| **fujiSims** (`fujisims.exe`) | Collection of Fujifilm looks (film simulation recipes): paste recipes copied from a web page, edit them, read the custom settings C1–C7 from the camera and write looks back (Windows, experimental). fotoLib uses the names to label and filter photos. |

![fotoLib gallery](crates/core/help/img/rating-galerie.jpg)

![fotoLib compare view](crates/core/help/img/rating-vergleich.jpg)

| fotoSync | fotoViewer |
|---|---|
| ![fotoSync overview](crates/core/help/img/sync-uebersicht.jpg) | ![fotoViewer](crates/core/help/img/viewer.jpg) |

(The screenshots show generated test images and the German interface; the English interface looks the same.)

## How it stores data

* **The files are the truth.** Ratings, pick/reject, "to delete" marks, keywords and face
  regions are written to **XMP sidecars** (`<name>.xmp`), compatible with Lightroom,
  digiKam and similar tools. The SQLite library database is only an index and cache and can
  be rebuilt from the files.
* A "shot" is one file name without extension in one folder, so `DSCF0001.RAF`,
  `DSCF0001.JPG` and `DSCF0001.HIF` belong together.
* Deleting goes to the recycle bin and always asks first.
* Configuration lives in `%APPDATA%\fotoSync\`. Database, preview cache, AI models and logs
  can be moved in the settings.
* Each program can run a small **MCP server** (HTTP, `127.0.0.1` only) so a local AI
  assistant can search and rate photos. It never deletes or moves files.

## Building

Requires a recent stable Rust toolchain (edition 2024).

```powershell
cargo build --release
```

The executables end up in `target\release`. Windows is the main target and the only one
that is tested; macOS and Linux are expected to compile but are not maintained.

### Known limitations

* **GPU acceleration is Windows-only.** Face recognition, image quality and AI rating run on
  ONNX Runtime with DirectML on Windows. On macOS and Linux they always run on the CPU, which
  works but is considerably slower on large libraries.
* **No build for Intel Macs.** ONNX Runtime ships no prebuilt runtime for `x86_64-apple-darwin`,
  so releases only contain Apple silicon (`macos-arm64`) packages for macOS.
* **Linux needs a recent distribution.** The prebuilt ONNX Runtime requires glibc 2.38 or newer
  (e.g. Ubuntu 24.04, Debian 13, Fedora 39 or later); the Linux package is built on Ubuntu 24.04.
* **macOS and Linux are untested.** Packages are built automatically but never tried on a real machine.

Optional runtime components:

* **Video playback** uses libVLC, loaded at runtime if VLC is installed.
* **Face recognition and AI quality rating** use ONNX Runtime (DirectML or CPU). The models
  (YuNet, SFace, SigLIP) are downloaded on first use and verified by SHA-256; see the
  built-in help for their sources and licenses.

## Help

Each program has an embedded help window in English and German (`?` button or F1) with the
keyboard shortcuts, the manual and the release notes of every version, see `crates/core/help/`
(English pages in `help/en/`). UI translations live in `crates/core/i18n/*.tsv` (see
`fotocore::i18n`).

## License

Licensed under the [PolyForm Shield License 1.0.0](LICENSE.md).

* **Free to use for any purpose** – privately and professionally, for example by
  photographers in their business.
* You may **modify** the software and **share** original or modified copies, together with
  the license terms and the `Required Notice` line from [LICENSE.md](LICENSE.md).
* **Not permitted:** providing any product that **competes** with this software – for
  example selling it, or a renamed or modified version of it, as your own photo management
  software, or offering it as a service. This applies even if the competing product is free.
* As stated above and in the license: no warranty, no liability, no obligations.
