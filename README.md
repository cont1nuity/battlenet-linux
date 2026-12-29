<div align="center">

<img src="docs/logo.svg" alt="Battle.net logo" width="120" height="120">

# Battle.net Linux Client

**An unofficial Battle.net launcher for Linux, written in Rust.**<br>
Install, update and start Blizzard games through Proton, with friends, chat, shop and news in one window.

**Not made or approved by Blizzard, and [against their EULA](#blizzards-eula). Using it can cost you your account.**

[![CI](https://github.com/muleyo/battlenet-linux/actions/workflows/ci.yml/badge.svg)](https://github.com/muleyo/battlenet-linux/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/muleyo/battlenet-linux?color=148eff)](https://github.com/muleyo/battlenet-linux/releases/latest)
[![License](https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-informational)](#license)
[![Website](https://img.shields.io/badge/website-muleyo.github.io-148eff)](https://muleyo.github.io/battlenet-linux/)
[![Sponsor](https://img.shields.io/badge/sponsor-%E2%99%A5-ea4aaa)](https://github.com/sponsors/muleyo)

<img src="docs/screenshots/main.png" alt="The launcher with the games library and the friends list" width="820">

</div>

> [!WARNING]
> **Using this launcher breaks Blizzard's End User License Agreement.** The EULA does not allow connecting to
> Battle.net with programs Blizzard has not authorized, and Blizzard has not authorized this one. They can suspend or
> close your Battle.net account for it, with everything on it and without a refund.
>
> Read [what the EULA says](#blizzards-eula) before you log in. If you can't afford to lose your account, use the
> official Battle.net app.

---

## What it is

The official Battle.net app does not run well under Wine, and the Agent it depends on is the part that breaks most
often. This project does not use either of them. It talks to Blizzard's patch servers and the Battle.net services
directly, the way the official client does, and starts the games with [Proton](https://github.com/ValveSoftware/Proton).

It has a graphical launcher that looks and behaves like the official one, and a command line tool for everything the
launcher does.

## Features

- **Install and update** games straight from Blizzard's CDN. Resumable, verified, with download limits.
  Existing installs (also from the official client) are picked up with "Add a game".
- **Download manager** with a queue you order by drag and drop: pause, resume, cancel, start now, and how many run at once.
- **Launch through Proton** with your own prefix, runtime, environment variables and arguments, per game.
  Proton and Proton-GE from Steam or `compatibilitytools.d` are found automatically.
- **Log in once.** Your Battle.net account, 2FA included, in a built-in window. The game starts logged in,
  with a fresh login every time. No password is stored.
- **Friends and chat.** Online status, what your friends play, favorites, whispers, unread counts, desktop notifications
  and a separate "Chats and Groups" window.
- **Shop, gifts and news** inside the launcher, signed in with your account.
- **Tray icon**, favorite games and the library (drag the games into the order you like), per-game settings, download limits: the options the official launcher has.
- **Updates for the launcher itself.** Settings, About, Check for updates looks for a new GitHub release. An AppImage
  can replace itself; other installs get a link to the release. After an update a What's new window shows the changes
  (it can be switched off), and Settings, About has the whole changelog.
- **Command line** (`bnet-client`) for scripting: `install`, `update`, `status`, `launch`, `login` and more.

<table>
  <tr>
    <td width="50%"><img src="docs/screenshots/menu.png" alt="Account menu"></td>
    <td width="50%"><img src="docs/screenshots/chats.png" alt="Chats and Groups window"></td>
  </tr>
  <tr>
    <td align="center"><sub>Account menu and status</sub></td>
    <td align="center"><sub>Chats and Groups window</sub></td>
  </tr>
</table>

## Install

### AppImage

Download `battlenet-linux-<version>-x86_64.AppImage` from the
[latest release](https://github.com/muleyo/battlenet-linux/releases/latest), then:

```sh
chmod +x battlenet-linux-*-x86_64.AppImage
./battlenet-linux-*-x86_64.AppImage          # the launcher
./battlenet-linux-*-x86_64.AppImage cli list # the command line tool
```

### Arch Linux (AUR)

Coming soon. New AUR registrations are closed at the moment, so there is no date yet. Until then, use the AppImage, or
build from source below.

### Tarball

The release also has a `.tar.gz` with the binaries, the desktop entry and the icon. It needs GTK 3 and WebKitGTK 4.1
on the system (see below).

### From source

You need Rust 1.96 or newer, and:

| | Debian / Ubuntu | Arch |
|---|---|---|
| Build tools | `build-essential pkg-config libclang-dev` | `base-devel clang` |
| GTK and WebKit | `libgtk-3-dev libwebkit2gtk-4.1-dev` | `gtk3 webkit2gtk-4.1` |
| WPE WebKit 2.54 or newer | `libwpewebkit-2.0-dev` | `wpewebkit` |
| Input and fonts | `libxkbcommon-dev libfontconfig1-dev` | `libxkbcommon fontconfig` |
| Login helper (Windows side) | `gcc-mingw-w64-x86-64` | `mingw-w64-gcc` (AUR) |

```sh
git clone git@github.com:muleyo/battlenet-linux.git
cd battlenet-linux
cargo build --release
target/release/bnet-client-gui
```

Without the MinGW compiler everything builds, but `bnet-client login` and starting games with the saved login are unavailable.
Keep `bnet-client-gui`, `bnet-client-web` and `bnet-client-login` in the same directory: the launcher starts the other two.

## Getting started

1. Start the launcher (`bnet-client-gui`, or "Battle.net" in your application menu).
2. **Add a game**: pick an existing install folder, or install one from Blizzard's servers.
3. **Log in** with the button in the top bar. Do it once; the launcher renews the game login itself.
   This is the step that puts your account at risk, see [Blizzard's EULA](#blizzards-eula).
4. Press **Play**.

The same from a terminal:

```sh
bnet-client runtimes                                   # Proton runtimes found on this machine
bnet-client add wow --root ~/Games/wow --prefix ~/Games/prefix
bnet-client login                                      # opens the login window once
bnet-client update wow                                 # bring the install up to date
bnet-client launch wow
bnet-client games                                      # everything that can be installed
bnet-client install d3 --region eu --locale enUS
```

Settings live in `~/.config/bnet-client/config.toml`, state (login, logs) in `~/.local/state/bnet-client/`.

## How it works

| Crate | What it does |
|---|---|
| `bnet-ngdp` | Blizzard's patch service: versions, CDN list, build info. |
| `bnet-tact` | TACT file formats: BLTE, encoding, install and download manifests, archive indexes. |
| `bnet-casc` | The local game storage (`Data/data`): indexes, archives and the shared-memory file. |
| `bnet-client` | The game manager: install and update, login, the Battle.net social connection, launching. |
| `bnet-proton` | Finds Proton runtimes and builds the environment to start a game with. |
| `bnet-client-gui` | The launcher, built with [Slint](https://slint.dev). |
| `bnet-client-login` | WebKitGTK helper: the login window. |
| `bnet-client-web` | WPE WebKit helper: draws the page view for shop, gifts and news on the graphics card. |
| `bnet-client-webproto` | The socket protocol between the launcher and `bnet-client-web`. |

## Notes

- **Wayland and X11.** The launcher is a native window on either. On Wayland the shop, gifts and news pages are drawn by
  WPE WebKit on the graphics card and shown on a subsurface of the launcher's window, so the compositor scrolls them
  like any other window (no copies, no Xwayland). That needs a compositor with `linux-dmabuf` v4, `wp_viewporter` and
  `wl_subcompositor` (KDE, GNOME, Sway and Hyprland have them). On X11 there is nothing to put a page on, so the helper
  reads each picture back from the graphics card (through EGL, which works on NVIDIA too) and the launcher draws it
  itself: a little more work for the processor, the same page.
  A session with both set uses Wayland; start it with `env -u WAYLAND_DISPLAY bnet-client` to use X11 (through Xwayland).
  `BNET_CLIENT_WEB_STATS=1` logs how many pictures the page makes per second on Wayland.
- **What Blizzard sees.** The launcher signs in the way the official app does, and under its name. That includes the
  app's description of your PC, sent with the login page: a random id and short hashes of the computer and user name,
  language, time zone, Windows version, processor, memory and network card. World of Warcraft has the same check
  built in.
- **Groups** in the chat window are not implemented yet; whispers and friends are.
- The first version has only been used with World of Warcraft in daily life. Other games install and launch through
  the same code, but are less tested. Reports are welcome.

## Blizzard's EULA

You accepted the [Blizzard End User License Agreement](https://www.blizzard.com/en-us/legal/fba4d00f-c7e4-4883-b8b9-1b4500a402ea/blizzard-end-user-license-agreement)
when you made your Battle.net account. Section 1.C lists what it does not allow. These parts are about programs like
this one (quoted from the version of March 21, 2024):

- "any connection using third-party programs or tools not expressly authorized by Blizzard"
- to "intercept, emulate or redirect the communication protocols used by Blizzard in any way, for any purpose"
- to "reverse engineer, derive source code from, modify, disassemble, decompile" the platform, which includes the
  Battle.net app

What that means for you:

- Blizzard may suspend or end your account and your game licenses, with or without a warning. You lose access to your
  games, characters, items and Battle.net balance, and there is no refund.
- The launcher is no cheat: it does not read or change a running game. The EULA forbids it all the same.
- We cannot tell you how likely a ban is, and we cannot help you get an account back.

This is our reading and not legal advice. The EULA changes, and yours may differ by region, so read the current one.

## Disclaimer

This is an independent project. It is **not affiliated with, endorsed by or connected to Blizzard Entertainment**.
Battle.net, its logo, World of Warcraft and the other game names are trademarks of Blizzard Entertainment, Inc. The
launcher uses your own Battle.net account and downloads the games from Blizzard's servers; it comes with no game files.
You use it at your own risk.

## Contributing

Issues and pull requests are welcome. Before you open a pull request:

```sh
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Releasing is described in [docs/RELEASING.md](docs/RELEASING.md).

## Contributors

The people who have contributed are listed in the launcher (Settings, About) and on the
[contributors page](https://github.com/muleyo/battlenet-linux/graphs/contributors).

## Sponsor

If the launcher is useful to you, you can support its development on
[GitHub Sponsors](https://github.com/sponsors/muleyo). Thank you.

## License

Licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
