# Changelog

## 0.2.0

- Fix the clippy warnings of the newer toolchain
- Make the AppImage build work with gdk-pixbuf that has built-in loaders
- Add clang to the build dependencies
- Fix the release build in the Arch container
- Fix release error
- Fix menu screenshot
- Update screenshots
- Show pages on X11 by reading them back from the graphics card
- Update Cargo.lock for libloading and rustix
- Document Wayland and X11 support
- Build in an Arch container
- Bundle WPE WebKit in the AppImage and depend on the X11 libraries again
- Keep the cookies of the login paths when the login window ends
- Customize the game page, check licenses and updates, and run on X11
- Read the test-region licenses and the licenses of a game account
- Show pages on X11 by reading them back from the graphics card
- Update Cargo.lock for the new crates and dependencies
- Document the Wayland-only requirement and the wpewebkit dependency
- Depend on wpewebkit and drop the X11 dependencies
- Run the launcher natively on Wayland and rebuild the Games tab
- Add all WoW versions to the catalog and read account state from the service
- Drop the GTK web helper and the forced X11 backend
- Add a WPE WebKit helper that renders shop, news and gifts offscreen
- Add the socket protocol between the launcher and the web helper
- Show a game's icon while it installs, and its own once it is installed
- Show the icon of a game that keeps its executable in the install folder
- Offer every game the Battle.net app installs
- Name the game in the install summary when its configuration names no folder
- Show the icons of the classic PTRs: try every icon group of an executable
- Start and show games other than WoW added from another launcher
- Import the games the official client knows of, with their lost WoW versions
- Add asked-for optional content instead of requiring it
- Name a game whose .build.info leaves the Product cell empty
- Name Classic Anniversary and Classic Era PTR
- Scroll the game list in the sidebar
- Drop the wrong AUR note on the mingw build dependency

## 0.1.9

- Read and save friend notes as the friend_note attribute, keep list data over bare change notifications, and log what the friend records hold
- Open the friend tooltip after 1 second instead of 2

## 0.1.8

- Move the game name below the art on the game page
- Log where games are looked for and what an import adds
- Remember the window size and restore it at launch
- Move Play, Options and the account selection to the bottom of the game page, and let Play close a running game
- Make Report an issue open a prefilled issue with anonymized logs
- Fix copying to the clipboard when wl-copy is installed on an X11 session
- Add a right-click option to set a note on a friend
- Show a tooltip on friends after 2 seconds with your note and how long you've been friends
- Show a name and icon for games friends play that the launcher can't install, like Diablo Immortal

## 0.1.7

- Stop a console window from flashing up when the login helper runs under Proton
- Import games from Faugus and Lutris
- Add all versions of a game folder at once
- List many more environment variables in the game settings help
- Give an existing install a Wine prefix of its own when none is chosen
- Added launcher.log which logs start facts and login outcomes
- Fixed a bug which would prevent the login window to show up
- Show the release build as a status on the commit

## 0.1.6

- Name the window bnet-client so desktops pick its own icon
- Add a start at login option
- Add Browse buttons for the install folder and the Wine prefix
- Add Report an issue and Show logs buttons to the About tab
- Keep logs apart from the saved logins and log what the login helper prints, use X11 for the login window, add Paste to the browser login
- Keep the changelog commit out of release notes, drop the two entries already there

## 0.1.5

- Allow only one launcher at a time, show the game icon and Blizzard's key art on game pages
- Use the bundled app icon for the window, tray and desktop entry, and name the icon file after its pixels so desktops refresh it
- Hide the game icon for Away, Busy and In App, say <1 minute for friends who just went offline

## 0.1.4

- Suggest Faugus's Battle.net folder as the install location
- Use the Battle.net logo as the app icon, name WoW products plainly, drop the dry run checkbox

## 0.1.3

- Fix the login window showing no login form on some graphics setups
- Add a workflow for AppImage test builds

## 0.1.2

- Pick up version from release
- Fix token helper failing inside the AppImage

## 0.1.1

The program is now called `bnet-client`, and the launcher got a lot of polish.

- Renamed from `bnr` to `bnet-client` (`bnet-client`, `bnet-client-gui`). Settings, logins and caches move over by themselves on the first start.
- Settings, About: check for updates on GitHub. An AppImage can update itself, other installs get a link to the release.
- A "What's new" window after an update (can be switched off), and a Changelog button in Settings, About. The About page also shows the repository and the contributors.
- Favorite games have their own section at the top of the games list; drag them into the order you like.
- Context menus and the account menu fade in and out. Smooth animations can be switched off in Settings, Interface.
- Interface settings: text size for the whole window and for chat messages, and switches to hide the shop, news, gifts and friends list.
- Chat: messages can be marked and copied, with a right-click menu (copy, copy message, copy the whole chat). Messages show the date and year.
- Friends who are in a game show its icon; WoW Classic, Forever and other versions are told apart, and friends whose game was not recognized before now show it.
- Game icons are downloaded for games that are not installed.
- News open in the embedded browser; a failed presence subscription is retried in smaller pieces.
- Login window: address bar and window buttons are back, and it carries the Battle.net icon, like the Chats and Groups window.
- Settings closes when you click outside of it.
- The AppImage bundles the TLS module it needs.
- The AUR package is not available yet (registrations are closed).

## 0.1.0

First public release.

- Install, update and repair Blizzard games from the patch servers (NGDP/TACT/CASC), with download limits.
- Start games through Proton with a per-game prefix, runtime, arguments and environment.
- Log in with a Battle.net account (2FA and security checks included); the game starts logged in.
- Launcher with friends list, favorites, chat, notifications, a Chats and Groups window and an account menu.
- Shop, gift inventory and news inside the launcher.
- Tray icon, favorite games, per-game settings.
- `bnr` command line tool.
- Packages: tarball, x86_64 AppImage, AUR (`battlenet-linux`).
