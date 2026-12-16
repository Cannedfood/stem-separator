Unpack the file for your system and run `stem`. The models are fetched in the app on first start.

| System | File |
| --- | --- |
| Linux (Ubuntu 24.04, Debian 13, Fedora 40 or newer) | `linux-x86_64`, or `linux-arm64` for ARM |
| Windows 10 or 11 | `windows-x86_64` |
| macOS 13.4 or newer, Apple Silicon | `macos-arm64` |

The Windows and macOS builds are new and hardly tested. They are not signed, so the system warns when you first start them:

- **Windows:** choose "More info", then "Run anyway".
- **macOS:** run `xattr -dr com.apple.quarantine stem-separator` in the folder you unpacked it to.
