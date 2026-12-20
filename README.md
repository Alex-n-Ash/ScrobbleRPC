# ScrobbleRPC

Show what you're scrobbling on **Last.fm** or **ListenBrainz** as your Discord Rich Presence, from a small Windows tray app. No modded Discord client is needed.

ScrobbleRPC is a port of the [MusicRichPresence](https://github.com/Equicord/Equicord/tree/main/src/plugins/musicRichPresence) plugin from Equicord, which is a fork of Vencord. All credit for the original goes to its authors (see [Credits](#credits)). The plugin sets the activity from inside a modded Discord client. ScrobbleRPC runs as its own program and sends the activity to the normal Discord desktop app over Discord's local RPC connection, the way games do.

<p>
  <img src="docs/flyout.png" alt="Tray flyout showing the current track" width="300">
  <img src="docs/settings.png" alt="Settings window with a Discord presence preview" width="520">
</p>

## Using it

1. Download `scrobblerpc.exe` from the [latest release](https://github.com/Alex-n-Ash/ScrobbleRPC/releases/latest) and run it. There's no installer. The first time, the settings window opens.
2. Pick your scrobbler, enter your username and click **Save settings**.
3. Keep Discord open. Your presence appears within a few seconds.

- **Left-click** the tray icon for the flyout: the current track, pause and refresh buttons, and quick toggles.
- **Double-click** it, or use **Settings** in the flyout, for the settings window.
- **Right-click** it for a short menu (open, settings, pause, quit).

Closing the settings window leaves ScrobbleRPC running in the tray. To stop it and clear your presence, use **Quit** in the flyout or the right-click menu.

Settings are stored in `%APPDATA%\ScrobbleRPC\config.toml`. The log is next to it in `scrobblerpc.log`, with the previous run's log in `scrobblerpc.previous.log`. The settings file can also be edited by hand, and changes are picked up automatically.

Requires Windows 10 or 11 with the Microsoft Edge WebView2 runtime, which is preinstalled on Windows 11 and on up-to-date Windows 10.

## Compared to the plugin

| Plugin feature | ScrobbleRPC |
| --- | --- |
| Last.fm via API key, falling back to scraping your profile | ✅ Same |
| ListenBrainz and self-hosted ListenBrainz-compatible instances | ✅ Same, including MusicBrainz / Cover Art Archive lookups and the YouTube thumbnail fallback |
| Clickable track, artist and album links | ✅ |
| Profile button | ✅ |
| "Listening to" instead of "Playing" | ✅ |
| Member-list display (artist / track / app name) | ✅ |
| Album cover on or off, missing-art behaviour, scrobbler logo badge | ✅ |
| Hide when Spotify is running | ✅ Checks for a running Spotify process instead of a Spotify activity |
| Custom status name / name format (`{artist}`, `{title}`…) | ❌ Discord ignores the activity name over RPC and shows the application's name instead. To change it, create your own Discord application and set its ID under **Advanced** |
| Hide if you have any other activity | ❌ Discord doesn't tell outside apps about your other activities |

New in the tray app: start with Windows, pause, refresh now, an adjustable polling interval, and a "Test connection" button.

ScrobbleRPC also hides a track that is stuck on "now playing". Last.fm and ListenBrainz often keep a track marked as playing long after you pause or stop, and the plugin would keep showing it. ScrobbleRPC hides the track once it has run past its length, when the service knows it, or after 15 minutes with no new scrobbles. A song on repeat counts as new scrobbles, so it keeps showing. The timeout can be changed under **Settings → Advanced**.

### Using your own Discord application

The text after "Playing" / "Listening to" is the name of the Discord application. To change it:

1. Create an application in the [Discord Developer Portal](https://discord.com/developers/applications) and name it what you want shown.
2. Under **Rich Presence → Art Assets**, upload images named `lastfm-small`, `lastfm-large`, `listenbrainz-small`, `listenbrainz-large` and `placeholder`.
3. Paste the application ID into **Settings → Advanced**.

## Building

Every push is built on a Windows runner by GitHub Actions: download `scrobblerpc-windows-x64` from the run's artifacts. Pushing a tag such as `v0.1.0` also publishes the exe as a GitHub release.

To build locally:

```bash
cargo build --release
```

Cross-compiling from Linux:

```bash
rustup target add x86_64-pc-windows-gnu
sudo apt install gcc-mingw-w64-x86-64
cargo build --release --target x86_64-pc-windows-gnu
```

Building and testing on Linux also needs `libgtk-3-dev`, `libwebkit2gtk-4.1-dev`, `libxdo-dev` and `libayatana-appindicator3-dev`.

### Project layout

- `src/discord.rs`: Discord IPC client (named pipe on Windows)
- `src/scrobbler/`: Last.fm and ListenBrainz backends
- `src/presence.rs`: builds the activity from a track and the settings
- `src/worker.rs`: background polling loop
- `src/ui.rs`, `ui/`: flyout and settings window (HTML shown in WebView2). The pages also open directly in a browser, which helps when working on them.

The UI uses Instrument Sans, Red Hat Text and Spline Sans Mono (SIL Open Font License, `ui/fonts/LICENSE-OFL.txt`), Material Symbols icons (Apache 2.0, `ui/LICENSE-material-symbols.txt`) and the [Catppuccin](https://catppuccin.com) Mocha palette.

## Credits

ScrobbleRPC wouldn't exist without the MusicRichPresence plugin and the people who wrote it:

- **rini**
- **V** ([Vendicated](https://github.com/Vendicated)), creator of Vencord
- **angelcube**
- **RuiNtD**
- **blahaj.zip**
- **archer_uwu**

The plugin's main file carries the copyright notice "Copyright (c) 2022 Sofia Lima", and its other files "Vendicated and contributors".

The Last.fm and ListenBrainz logic, the page-scraping fallback (including its workaround for Last.fm's anti-spam page), the settings and the activity layout are all ported from their code. ScrobbleRPC also uses the plugin's Discord application (`1108588077900898414`) and its art assets by default.

Thanks as well to the [Vencord](https://github.com/Vendicated/Vencord) and [Equicord](https://github.com/Equicord/Equicord) projects, where the plugin lives.

ScrobbleRPC is an independent project. It isn't affiliated with or endorsed by Vencord, Equicord, Last.fm, ListenBrainz or Discord, so please report ScrobbleRPC problems here rather than to the plugin's authors.

## License

GPL-3.0-or-later, the same as the plugin it's based on. Copyright of the ported code stays with the original authors.
