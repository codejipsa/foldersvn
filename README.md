# FolderSVN

**English** | [한국어](README.ko.md)

> **Your AI coding agent broke the project? Roll the folder back in one click, without spending a single token.**
>
> Automatic folder snapshots for Windows. Works with Claude Code, Codex, Cursor or any other tool, completely offline.
>
> ⬇️ **[Download for Windows (latest release)](https://github.com/codejipsa/foldersvn/releases/latest)**

FolderSVN is a Windows backup tool that watches the folders you register and saves a numbered snapshot every time their files change.
There is nothing to commit by hand. You can roll a whole folder, or just a few files, back to how it looked on any day.

It never connects to the internet. All data stays on this PC and in a storage folder you choose (an external drive, a NAS, and so on).

![Home screen](docs/images/home.png)

## When to use it

- When Claude Code, Codex or another AI agent edits the wrong files, and asking it to undo the damage would cost more tokens (and more mistakes)
- When a document gets corrupted while saving, including DRM-protected office files. Every save becomes a snapshot, so you get back the version saved right before it broke. Any file type works: photos, documents, code
- Photo studios: when a client's photo is deleted by mistake or an edited version overwrites the original. Nothing is uploaded anywhere, so client photos never leave this PC and your own drives
- Shared PCs: lock the app with a PIN so nobody else can roll back and wipe out someone's work
- Folders where Git is too much hassle: documents, design files, configuration files, old in-house projects
- Projects that already use Git, when you also want to keep what changed between commits, files caught by `.gitignore`, and large binaries
- When a file was deleted or overwritten by mistake and you want yesterday's version back
- When you want to see the work history of many projects at a glance on a calendar

## Features

**Automatic backup**
- Watches registered folders and saves a new snapshot once changes settle down.
- Files that changed while the program was closed are compared and saved the next time it starts.
- Identical files are stored only once. Contents are identified by their SHA-256 hash, so storage barely grows as snapshots pile up.
- Choose folders and files to exclude. You can still keep selected files inside an excluded folder.
- Lock and temporary files from Office (`~$report.xlsx`, `~WRL0001.tmp`, `ppt1A2B.tmp`) and LibreOffice (`.~lock.*#`) are never saved.

**Restore**
- Pick a snapshot and roll the whole folder back to that point. Undo and redo let you move back and forth afterwards.
- Pick only the files you need from the list of changed files and restore just those.
- Double-click a document or image (Excel, Word, PowerPoint, PDF, HWP, ...) in a snapshot to open that version read-only, without restoring it.
- Compare two snapshots and view line-by-line differences in file contents.
- Protect files that must never be rolled back, such as production settings or license files, with "restore protection".

**Calendar and history**
- The home calendar shows colored dots for how many times each project was saved on each day.
- Click a date on a project calendar to see that day's snapshots and notes. "Collect" shows only the days with saves.
- Leave notes on dates, snapshots, files, and folders.

![Project screen](docs/images/project.png)

**Project management**
- Drag the list on the left to reorder projects. Tag each one with a stage: start, prototype, development, build-out, completion, or maintenance.
- Enter a development period to see the days remaining (D-day). After the end date, it shows how long development took, such as "8 months 27 days".
- Maintenance periods show the time so far while active, or the time until the closing date once closed.
- Keep handover records, separating what you handed over from what you received from the previous owner.

![Schedule settings](docs/images/schedule.png)

**Storage**
- Snapshots from every project are collected in one storage folder. With that folder, you can continue on a new PC.
- Copy the whole storage folder to another drive on a schedule: incremental copy, dated folders, or overwrite.
- Move the storage folder, or move a source folder to another drive, and the history carries on.

**Safety**
- If the power goes out while saving, restoring, or copying storage, the next start either finishes the job or puts things back as they were.
- If a snapshot file is damaged, only that snapshot is flagged and everything else keeps working.
- Source folders are never deleted. Functions that delete backup data only touch the storage side.
- Lock the app with a PIN.

**Other**
- Closing the window sends it to the tray, where it keeps watching. It can start with Windows.
- Windows notifications tell you when a snapshot is saved: every time, only when it takes long, or never.
- English and Korean interface. It follows the Windows display language and can be changed in Settings.

## Install

No installer. Download the zip and run it.

1. Download `FolderSVN-<version>-windows-x64.zip` from [Releases](https://github.com/codejipsa/foldersvn/releases/latest).
2. Unzip it anywhere.
3. Run `foldersvn-gui.exe`.

To uninstall, quit the program and delete the unzipped folder. If you turned on "Start with Windows" in settings, turn it off first.

Requirements
- Windows 10 or 11 (64-bit)
- Microsoft Edge WebView2 Runtime (included in Windows 11)

## Getting started

1. In settings, choose a storage folder. A different drive from your source folders is recommended.
2. Click "+ Add" to register a folder to back up.
3. Check the first snapshot and confirm it. Exclude folders you don't need (build output, downloaded libraries, and so on) at this step.
4. From then on, it saves automatically whenever files change.

## Building from source

Requirements
- [Rust](https://www.rust-lang.org/tools/install) stable (`x86_64-pc-windows-msvc`)
- Visual Studio Build Tools with the "Desktop development with C++" workload

```powershell
git clone https://github.com/codejipsa/foldersvn.git
cd foldersvn
cargo build --release --workspace
```

Output goes to `target\release\`.

| File | Description |
| --- | --- |
| `foldersvn-gui.exe` | The desktop app |
| `foldersvn-cli.exe` | Command-line tool (`init`, `snap`, `watch`, `list`, `rollback`, `show`, and more) |

Tests

```powershell
cargo test --workspace
```

Build the release zip (written to `dist\`)

```powershell
powershell -ExecutionPolicy Bypass -File packaging\make-zip.ps1
```

## Where data is stored

| Location | Contents |
| --- | --- |
| Storage folder (set in settings) | Snapshots, file contents, notes, schedules |
| `%USERPROFILE%\.foldersvn\registry.json` | List of registered projects |
| `%APPDATA%\foldersvn\` | App settings, language, project colors and stages |
| `.foldersvn-link` in each project folder | A small hidden file pointing to the project in storage. Recreated automatically if deleted |

Uninstalling leaves the storage folder in place. Reinstall, choose the same storage folder, and continue where you left off.

## Layout

```
src/        Core: backup, restore, storage, watching (library + CLI)
gui/        Tauri 2 desktop app
ui/         Interface (HTML, CSS, JavaScript, no build step)
tests/      Integration tests
```

## Known limitations

- Tested on Windows only.
- Designed for one user at a time. Several PCs writing to the same storage folder at once is not supported.

## Author

codejipsa

## Contact

Please report bugs and suggestions in [Issues](https://github.com/codejipsa/foldersvn/issues).

## License

[Apache License 2.0](LICENSE). If you reuse or redistribute the code, keep the [NOTICE](NOTICE) file and the copyright headers at the top of the source files.
