# Drive for Telegram - Wanqiua

This Windows x64 distribution is independently maintained by wanqiua. It is a modified version of [Telegram Drive](https://github.com/caamer20/Telegram-Drive), Copyright © 2026 Cameron Amer and contributors. It is distributed under [GPL-3.0-only](../LICENSE). The upstream project and Telegram do not publish or endorse these builds. Third-party components retain their licenses and notices.

## Downloads

Download the installer or portable ZIP from [the fork's Releases page](https://github.com/wanqiua/Telegram-Drive/releases). Each release provides the exact corresponding source, build instructions and SHA-256 checksums. The fork uses its own application identity, icon, download and support links, and does not use upstream automatic updates. Check for updates in Settings to open the fork's release page.

- The installer is an NSIS setup executable. It uses the current Windows user's app-data paths and includes the Microsoft-signed Visual C++ v14 x64 Redistributable and full offline WebView2 Runtime installer. Setup detects and installs missing runtimes from the package.
- Extract the entire portable ZIP to a writable directory and run `Start.cmd`. Its launcher verifies both bundled Microsoft-signed offline runtime installers and installs missing dependencies before starting the app. Windows may request administrator approval to install the VC++ runtime. Runtime setup can add shared Windows components. The app stores its profile, WebView2 data, cache and logs under `app-data` next to the executable. Windows Credential Manager keeps secure credentials on the current Windows account. After moving to a different user or computer, enter your credentials again.
- These Windows binaries are unsigned. The release provides SHA-256 checksums for both distributions and the corresponding source ZIP.

The fork uses separate profiles and credential namespaces from the upstream desktop app. The Windows fork builds do not provision upstream supporter checkout credentials. Upstream purchases and recovery continue to use the upstream application and its [supporter terms](../SUPPORTER_TERMS.md).

## Build and publish

On Windows x64, install Node.js 22 or newer, 7-Zip, the MSVC C++ build tools with Windows SDK, and Rust via rustup. The repository pins its Rust toolchain. Run from the top level of the matching source tree in PowerShell 7.

```powershell
npm --prefix app ci
./scripts/build-fork-windows.ps1 -OutputDirectory ./fork-windows-output
```

The command downloads and verifies Microsoft's signed VC++ runtime, then builds the installer and separate portable executable from the lockfiles. It verifies both offline runtime installers in the completed packages. CI exercises repeated portable dependency preparation and startup through the shipped launcher. The source ZIP is made from the tracked commit by GitHub Actions and is uploaded next to the binaries. To build from the published source ZIP, extract it and run the same commands. Git is required for Cargo's locked Git dependencies and for the repository release workflow.

For a new release, review every outgoing commit for private project files and run the repository's publication check before pushing. Tag the reviewed version with `fork-windows-v<app version>-r<revision>` and push that tag to `wanqiua/Telegram-Drive`. This triggers the **Fork Windows release** workflow. The workflow verifies the tag's source, builds without publishing credentials, tests the installed and extracted packages on Windows, and uploads verified assets to a draft release. It publishes after the asset upload succeeds. The fork's tag namespace is separate from the upstream desktop release tags.
