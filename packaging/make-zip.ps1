# Copyright 2026 코드집사 (codejipsa)
# https://github.com/codejipsa/foldersvn
# SPDX-License-Identifier: Apache-2.0
# 2026-12-07: Packs the release build into a zip that runs without installation. Output goes to dist\.
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$version = (Get-Content "$root\gui\tauri.conf.json" -Raw | ConvertFrom-Json).version
$name = "FolderSVN-$version-windows-x64"
$stage = Join-Path $root "dist\$name"
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force $stage | Out-Null
Copy-Item "$root\target\release\foldersvn-gui.exe", "$root\target\release\foldersvn-cli.exe", "$root\LICENSE", "$root\NOTICE" $stage
Copy-Item "$root\packaging\*.txt" $stage
$zip = Join-Path $root "dist\$name.zip"
if (Test-Path $zip) { Remove-Item $zip -Force }
Compress-Archive -Path $stage -DestinationPath $zip
Get-Item $zip | Select-Object FullName, Length
