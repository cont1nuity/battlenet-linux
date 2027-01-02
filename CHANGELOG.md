# Changelog

## 0.2.6

- Choose what the launcher shows when it starts
- Show the installed and the new version of a game with an update
- Play, update or install a game right from its card
- Keep finished versions of World of Warcraft playable when the official client leaves them out
- Make a folder only once when the file list spells it in two ways
- Show and close games that something else started
- Fixed sign in to PTR and beta versions on the test servers
- Let PTR and beta versions ask for the game account

## 0.2.5

- Make the Close Game button red like the Cancel button
- Keep each game's NVIDIA shader cache in its own Wine prefix
- Say in plain words what went wrong, and point to the logs
- Show the status of friends added while the launcher is running
- Show Blizzard's flat game icons in the friends list

## 0.2.4

- Sign in and download the way the official client does
- Delete a game from the disk, and clean up data no installed version needs any more
- Start a second game while another one is running, and close only the version you chose
- Pause a download with the game's main button
- Ask for the language and optional parts before a game that is already set up installs
- Cancel an install in the Download Manager, and choose whether its files are kept
- Find WoW versions that wait for an update when a folder is added, and show which ones cannot be played right now
- Add Classic Beta to the list of games, and offer the WoW Beta to invited players when Blizzard reopens it
- Show each WoW version with the art Blizzard uses for it
- Leave out optional downloads nobody asked for, such as WoW's high-resolution assets
- Remember the languages and optional parts of a game for its next install
- Keep WoW starting while the install of another version is unfinished
- Keep your settings when saving them is interrupted or the file cannot be read
- Show the install folder in the game settings
- Use one device id for all new Wine prefixes
- Let Alt+F4 follow the tray setting, and hide the window from the tray menu
- Show the whole text of buttons and tabs, also after the window was hidden to the tray
- Make the Cancel button red

## 0.2.3

- Give each new game its own Wine prefix, or the one you choose
- Order the games in the library by drag and drop
- Search the list of games when installing one
- Move through the list of games with the arrow keys, and forget a deleted Wine prefix
- Show only the games you own under My Games, and every game under All Games

## 0.2.2

Maintenance release.

## 0.2.1

- Shrink the progress bar text to fit inside the bar
- Add a Download Manager with a queue
- Steady download figures, disk usage, and cancelling an install
- Install and update games whose files are laid out differently
- Check daily that the user agent still matches the official app
- Keep the wheel inside the Download Manager
- Grow the selected version in place, and scroll the versions with the wheel
- Scroll long menus, and open Game Settings at the game
- Try failed downloads again at the next start
- Take the storage folder from the game's configuration, read key names right
- Notice that a game has ended when only Proton is left
- Leave Proton alone when a game ends, and find games called by bare name
- Give the account a region of its own
- Give game windows the class umu and Lutris give them
- Test that GAMEID reaches the game, and read Lutris' UMU_ID too
- Keep the region and the logins safe from each other
- Start every game with a fresh login and the official client's arguments
- Download the next pieces while others are stored
- Save the login that lasts
- Answer the chat service when it asks whether anyone is there
- Do not open the browser when the login window is closed by hand
- Remove the folder of a cancelled install, not only its files
- Choose the languages and parts of a game, and see how large they are
- Keep a game's language unless another one is picked in the launcher
- Keep the new login when a game starts while chat is offline
- Save a game's language in Modify Install only when it was picked

## 0.2.0

- Run natively on Wayland, and on X11 and Xwayland too, with a rebuilt Games tab
- Show the shop, news and gifts pages in the launcher itself
- Customize the game page: news, carousel, artwork and the version and account lists can be switched, tiles resized and versions put side by side in the order you want
- Show an "Upgrade Available" button when a license lacks the newest expansion, hidden for banned or locked licenses
- Add the PTR and Beta licenses of an account, and let each version of a game play with its own license
- Add all WoW versions to the catalog, including Beta and XPTR, and show the account state and game time
- Check for updates in the background and offer them in a popup; non-AppImage installs can update too, and the tray's Check for Updates answers there
- Keep the Battle.net login when the login window closes
- Show a game's icon while it installs, and its own once it is installed
- Show the icon of a game that keeps its executable in the install folder
- Offer every game the Battle.net app installs
- Import the games the official client knows of, with their lost WoW versions
- Start and show games other than WoW added from another launcher
- Add asked-for optional content instead of requiring it
- Name Classic Anniversary and Classic Era PTR, and games whose .build.info leaves the Product cell empty
- Scroll the game list in the sidebar
- Fit the text of the progress bar inside the bar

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
