FolderSVN

A backup tool that saves a snapshot of each registered folder every time it changes.
It never connects to the internet.

Run
  Run foldersvn-gui.exe. There is no installer.
  Requires Windows 10/11 64-bit and the Microsoft Edge WebView2 Runtime
  (included in Windows 11).
  The interface follows the Windows display language (English or Korean).
  You can change it in Settings > Language.

Getting started
  1. In Settings, choose a folder to use as storage. A drive other than the source is recommended.
  2. Register a folder to back up with "+ Add".
  3. Review the first snapshot and press "Clean up and confirm baseline".
  4. From then on, every change is saved automatically.

Where data is stored
  Snapshots and file contents   The storage folder chosen in Settings
  Registered projects           %USERPROFILE%\.foldersvn\
  App settings                  %APPDATA%\foldersvn\
  Deleting this folder leaves the storage in place. Download again and choose the same storage to continue.

Uninstall
  Right-click the tray icon > Quit, then delete this folder.
  If you turned on "Start automatically with Windows", turn it off first.

foldersvn-cli.exe is a command-line tool. Run foldersvn-cli --help for usage.

Author   codejipsa (코드집사)
License  Apache License 2.0 (see LICENSE and NOTICE)
