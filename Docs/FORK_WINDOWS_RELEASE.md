# Drive for Telegram - Wanqiua

This Windows x64 distribution is independently maintained by wanqiua. It is a modified version of [Telegram Drive](https://github.com/caamer20/Telegram-Drive), Copyright © 2026 Cameron Amer and contributors. It is distributed under [GPL-3.0-only](../LICENSE). The upstream project and Telegram do not publish or endorse these builds. Third-party components retain their licenses and notices.

## Downloads

Download the installer or portable ZIP from [the fork's Releases page](https://github.com/wanqiua/Telegram-Drive/releases). Each release provides the exact corresponding source, build instructions and SHA-256 checksums. Settings → About shows the revision and Git commit. A `-local` suffix identifies a build with local changes.

- Run the NSIS installer for the installed edition. It uses the current Windows user's app-data paths.
- For the portable edition, extract the entire ZIP to a writable directory and run `Start.cmd`. The profile, WebView2 data, cache and logs live under `app-data` next to the executable. Windows Credential Manager keeps secure credentials on the current Windows account. After moving to a different user or computer, enter your credentials again.
- Both launch paths check for Visual C++ v14 x64 and WebView2. When a runtime is missing, setup downloads it from Microsoft and checks its Microsoft signature before installation. Allow internet access and approve elevation if Windows requests it. For offline use, first install [VC++ x64](https://aka.ms/vc14/vc_redist.x64.exe) and [WebView2](https://developer.microsoft.com/microsoft-edge/webview2/) on the computer.
- For transcoding, video splitting and merging, install [FFmpeg and FFprobe](https://ffmpeg.org/download.html#build-windows) together and add their bin directory to PATH. Restart the application after changing PATH. Release tests use FFmpeg 9.1.

## Windows updates

Install r10 manually once when upgrading from r9 or earlier. For a portable upgrade, quit the old app from the tray, back up the portable folder, then extract the new ZIP into the old directory, keeping `app-data`. The installer, portable build and upstream app use separate profiles and credential namespaces.

The fork checks [its own GitHub releases](https://github.com/wanqiua/Telegram-Drive/releases) at startup and every six hours. Settings → About lets you disable automatic checks or check manually. It compares stable Windows versions and numeric fork revisions. Choose **Update & Restart** to download the matching installer or portable ZIP. Finish or pause transfers before updating. A failed download or failed integrity check leaves the running version available for retry. Portable updates replace only the program, launcher and notices alongside `app-data`.

These Windows builds are unsigned. The app uses HTTPS and checks the file size and SHA-256 supplied by GitHub before starting installation. For manual downloads, compare the SHA-256 with `SHA256SUMS.txt`.

## Build and publish

On Windows x64, install Node.js 22.20+ or 24.12+, 7-Zip, the MSVC C++ build tools with Windows SDK, and Rust via rustup. The repository pins its Rust toolchain. Run from the top level of the matching source tree in PowerShell 7.

```powershell
npm --prefix app ci
./app/node_modules/.bin/playwright.cmd install chromium
./scripts/build-fork-windows.ps1 -OutputDirectory ./fork-windows-output -Revision r10
```

Use the revision from the release tag. An archive build also needs -SourceCommit followed by the Git commit in the release notes. The default build omits offline runtime installers, media executables and their DLLs. It runs Chromium journeys with a controlled native boundary and inspects each extracted package for the tested JavaScript bytes, desktop features, credential namespace and expected file list. CI prepares pinned media tools only in the test job, exercises the installed application and portable launcher in the package job, and requires both jobs to succeed before publication. The source ZIP comes from the exact tagged commit. Git is required for Cargo's locked Git dependencies and the release workflow.

For a new release, review every outgoing commit for private project files and run the repository's publication check before pushing. Tag the reviewed version with `fork-windows-v<app version>-r<revision>` and push that tag to `wanqiua/Telegram-Drive`. This triggers the **Fork Windows release** workflow. The workflow verifies the tag's source, builds without publishing credentials, tests the installed and extracted packages on Windows, and uploads verified assets to a draft release. It publishes after the asset upload succeeds. The fork's tag namespace is separate from the upstream desktop release tags.
