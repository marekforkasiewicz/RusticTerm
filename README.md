# RusticTerm

**A free, open source SSH client with SFTP, RDP, telnet and serial in one window.**
An alternative to MobaXterm and PuTTY for Windows and Linux. The goal is to build
a Swiss Army knife for admins: every connection you need during the day in one place.

It has tabs, split panes, saved sessions and a local shell. A native desktop app for Windows and Linux, built with Rust and
Tauri. No account, no subscription, no telemetry. MIT licence.

Written with the help of local AI.

![RusticTerm main window](docs/screenshot.png)
*Demo data.*

> **Status: early (0.x).** The features listed below work, but expect
> rough edges. Read [Security notes](#security-notes) before you store passwords in it.

## What it does today

- **SSH:** password, key (with passphrase), keyboard-interactive and SSH agent
  login. Jump host. Local, remote and dynamic (SOCKS) port forwarding. Host keys
  are checked, and you are asked on first contact or when a key changes.
- **SFTP panel:** browse the server of an open SSH session, upload (also by drag
  and drop) and download with progress. Create, rename and delete files, change
  permissions, edit a text file in place. The panel follows `cd` in the terminal
  (bash, zsh, fish).
- **RDP:** runs in a tab, with clipboard sync and resizing.
- **Telnet, serial and local shell** in the same tabs. Serial has configurable
  baud rate, data bits, parity and stop bits.
- **Tabs and split panes.** Type into several panes at once with broadcast input.
- **Sessions:** search, recents, duplicate, quick connect. Import from Tabby and
  `ssh_config`. Export and import of the whole configuration.
- **Picks up where you left off:** automatic reconnect, saved terminal output,
  optional restore of open tabs.
- **Full colour terminal** with 17 colour schemes (Dracula, Nord, Solarized, Gruvbox,
  Tokyo Night and others), picked from a list with a live preview.
- **Light and dark theme,** Polish and English.

![Coloured terminal output in the Dracula scheme](docs/terminal-colors.png)
*The colours come from the programs you run, here `ls` and `git diff`. Demo data.*

![Choosing a colour scheme in Settings](docs/color-schemes.png)
*Settings, Appearance, Color scheme. Demo data.*

## Where it is going

Planned, not done yet. The order may change.

- [ ] Many servers: session groups, open a whole group, macros, a command to run after connecting
- [ ] Tunnel manager, master password, SSH key generator
- [ ] Terminal: keyword highlighting, session log, warning before a multi-line paste
- [ ] VNC, FTP, Mosh, RDP sound and drives, X11 forwarding

Missing something you use every day? Open an issue and describe the task, not
just the feature name.

## Install

Download from [Releases](../../releases). `SHA256SUMS` has the checksums.

| System | File |
|---|---|
| Windows 10/11 (64-bit) | `RusticTerm_<version>_x64-setup.exe` |
| Ubuntu 22.04+, Debian 12+ | `RusticTerm_<version>_amd64.deb` |
| Fedora and other RPM systems | `RusticTerm-<version>-1.x86_64.rpm` |
| Other 64-bit Linux | `RusticTerm_<version>_amd64.AppImage` |

The Windows installer is not code-signed, so SmartScreen may warn you. Check the
checksum, or [build it yourself](#build).

**Coming from Termix?** That was the previous name of this app.
Sessions, settings, known hosts and saved passwords are carried over on first
start. The old files stay where they were.

## Build

You need [Rust](https://rustup.rs) and the Tauri CLI. There is no Node.js build step.

```bash
cargo install tauri-cli --version "^2" --locked
```

**Windows:** the MSVC toolchain and the
[WebView2 runtime](https://developer.microsoft.com/microsoft-edge/webview2/)
(already present on Windows 11).

**Linux (Debian, Ubuntu):**

```bash
sudo apt install build-essential pkg-config libwebkit2gtk-4.1-dev libssl-dev \
  libudev-dev libxdo-dev libayatana-appindicator3-dev librsvg2-dev
```

Then, on either system:

```bash
cd src-tauri
cargo tauri build     # packages go to target/release/bundle/
cargo tauri dev       # or run it for development
cargo test            # backend tests; frontend: node --test in frontend/js
```

Every push and pull request is checked on GitHub. To run the same checks locally:

```sh
(cd src-tauri && cargo fmt --check && cargo clippy --all-targets --locked -- -D warnings)
npm ci && npm run lint && npm test   # Node.js is needed only for these checks
```

## Code signing policy

The Windows installers are not signed yet. The plan is to use the free code
signing for open source projects from [SignPath Foundation](https://signpath.org).
Nothing has been granted yet.

- Committer, reviewer and approver: [Marek Forkasiewicz](https://github.com/marekforkasiewicz)
- Only installers built by GitHub Actions from a tag in this repository will be
  signed, and every release is approved by hand.

**Privacy:** this program will not transfer any information to other networked
systems unless specifically requested by the user or the person installing or
operating it.

## Keyboard shortcuts

| Shortcut | Action |
|---|---|
| `Ctrl+T` / `Ctrl+W` | New tab / close tab |
| `Ctrl+K` | Quick connect |
| `Ctrl+F` | Search in terminal output |
| `Ctrl+Shift+C` / `Ctrl+Shift+V` | Copy / paste |
| `Ctrl+Insert` / `Shift+Insert` | Copy / paste |
| `Ctrl+=` / `Ctrl+-`, `Ctrl+scroll` | Font size (over the file panel: size of the panel text) |

On Windows `Ctrl+C` copies when text is selected and sends `^C` when it is not.

## Security notes

- **Passwords** go to the system store: Credential Manager on Windows, Secret
  Service on Linux. If no store is available, they stay **in plain text** in
  `sessions.json`.
- **Key passphrases and jump host passwords,** if you save them, are always kept in
  plain text in `sessions.json`. An SSH agent avoids that.
- **Backups may hold old passwords.** When passwords are moved from the file to
  the system store, the original is kept as `sessions.json.bak`. Delete it once
  everything works.
- **Terminal output is saved to disk** in `scrollback.json`, unencrypted, so that
  it can be restored later. Anything printed on screen can end up there.
- **Exporting "with secrets"** writes real passwords to the exported file.
- There is no master password yet.

Data lives in `%APPDATA%\rusticterm\` on Windows and `~/.config/rusticterm/` on Linux.

Found a security problem? Please report it privately through the
[Security](../../security) tab, not in a public issue.

## Known limitations

- RDP has no sound, drive sharing or `/admin` session yet.
- No X11 forwarding.
- macOS is not built or tested.

## How it is made

Written with the help of a local AI model running on the author's own hardware. Designed and directed by Marek Forkasiewicz, and checked with automated
tests and scripts that drive the real window.

It stands on other people's work, above all
[Tauri](https://github.com/tauri-apps/tauri),
[russh](https://github.com/Eugeny/russh),
[IronRDP](https://github.com/Devolutions/IronRDP) and
[xterm.js](https://github.com/xtermjs/xterm.js). Some colour schemes come from
[Tabby](https://github.com/Eugeny/tabby). The full list is in
[THIRD-PARTY.md](THIRD-PARTY.md).

## Licence

[MIT](LICENSE)
