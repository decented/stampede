# Stampede

Laser-eyed ostrich racing: a Mario Kart-style arcade racer, native Rust, no
game engine. Android (arm64) and desktop Linux from one codebase.

Builds are on the [GitHub releases](https://github.com/decented/stampede/releases)
page: the Android APK, and an AppImage and a .deb for x86_64 Linux. The APK is
also on Zapstore, and an installed copy offers new versions in-app; the Linux
packages do not update themselves. To build from source, see
[Desktop](#desktop) and [Linux packages](#linux-packages-deb-and-appimage).

## Playing with others

- **Alone or nearby: no sign-in.** Racing solo, training, designing tracks, and
  hosting or joining a nearby game, on the same Wi-Fi or over Bluetooth, all
  work without an account.
- **Online: sign in with My Signet.** Hosting with a room code, joining by code
  or link, invites and Keeps need it.

Anyone on the same Wi-Fi can join a room they see under Nearby games. There is
no Accept step, and that includes the Wi-Fi side of an online room. Someone who
is not signed in shows the others the name they typed, their ostrich and the
words "not signed in". That name proves nothing about who they are.

**Bluetooth** is for phones close together with no Wi-Fi and no internet. It needs
Android 10 or later. The host turns it on in the lobby, and the phone remembers
that. The others tap Look under Nearby games and then Ask. The host says yes or no
to each of them; until a yes they see only a room number, never the host's name.
Up to three players can be on Bluetooth in one room, beside the Wi-Fi players.
Their phones get race updates 15 times a second instead of 30. A room with a
Bluetooth player in it can't be protected by a backup phone.

Two things to know. A player who taps Ask shows that host their game's lasting key,
and their My Signet approval if they are signed in, before the host has shown who
they are: anyone close by can call a game "Bluetooth game 1A2B". And a room can be
found over Bluetooth until its host leaves or turns Bluetooth off, during a race too, so that
a player who dropped out can find it again and join the next round.

## Layout

One cargo workspace. Each crate has an API note in `docs/api/`.

| Path | What it is |
| --- | --- |
| `app/` (crate `stampede`) | The app shell: window, GPU surface, input, screens, Android glue, headless screenshots. [docs/api/app-shell.md](docs/api/app-shell.md) |
| `crates/race-core` | The pure race sim: tracks, physics, items, rules, bots. No IO, clocks or threads. [docs/api/race-core.md](docs/api/race-core.md) |
| `crates/race-session` | Multiplayer: lobby, host authority, client prediction, transports, and the `stampede-headless` host. [docs/api/race-session.md](docs/api/race-session.md) |
| `crates/race-authority` | The race rules as an import-free Fray authority component. |
| `crates/race-render` | The wgpu 3D renderer. [docs/api/race-render.md](docs/api/race-render.md) |
| `crates/character-render` | Rigged glTF characters, drawn with wgpu. [docs/api/character-render.md](docs/api/character-render.md) |
| `crates/race-audio` | Synthesised sound and music. [docs/api/race-audio.md](docs/api/race-audio.md) |
| `deploy/keep/` | A Keep (a host with no player of its own) in Docker. [deploy/keep/README.md](deploy/keep/README.md) |
| `qualification/` | Builds the authority component from public source alone. [qualification/README.md](qualification/README.md) |

## Source dependencies

The public libraries Stampede builds on come in as git dependencies pinned by
revision, so cargo fetches them itself and no sibling checkout is needed to
build or test: [fray](https://github.com/forgesworn/fray) (`fray-session`,
`fray-net`, `fray-relays`, `fray-keep`, and `fray-netlab` for tests; every fray
crate must use the same revision, or cargo builds two copies whose types don't
match),
[signet-play](https://github.com/forgesworn/signet-play) (`decented-signet`,
the sign-in layer) and
[nostr-release-kit](https://github.com/forgesworn/nostr-release-kit) (in-app
updates, More games and the release publisher). `Cargo.lock` pins everything
else. The authority guest's WIT contract is a byte copy of fray-session's, in
`crates/race-authority/wit`. Building the APK also compiles
the kit's Java, so `tools/build-apk.sh` needs a checkout of the kit at the pinned
revision (`../forgesworn/nostr-release-kit` by default, or set `KIT`), and refuses
any other revision. Publishing a release is covered under [Releases](#releases).

## Desktop

```sh
export CARGO_TARGET_DIR=~/.cache/twangthang-target   # shared with Twang Thang (disk is tight)
cargo run -p stampede                                 # 1600x720 window, starts on the splash
cargo run -p stampede -- --screen home                # skip the splash
STAMPEDE_NO_VSYNC=1 cargo run -p stampede             # if frames stall ~1 s each (X11 Fifo)
cargo run -p stampede -- --help                       # every option
cargo test -p stampede
cargo test -p stampede --lib an_armed_lobby_at_33_ms -- --ignored --test-threads=1   # real-time lobby check, on its own
cargo test --workspace                                # everything
cargo test -p race-session --test migration -- --test-threads=2   # see below
```

The `race-session` migration suite runs on real clocks. At full parallelism it
fails intermittently, a different test each time; with `--test-threads=2` it
passes. Do not run it alongside another build.

Keys: Esc = Back. Mouse: left button = a finger, right button = a second finger.
Driving: Left/Right or A/D steer, Space jumps, Shift drifts, J fires the laser,
K uses an item, B looks back, C changes camera, P pauses.

### Phone as a controller (desktop only)

A companion launcher can start the game with `JOYSTICK_PIPE=1` and write
controller samples to its stdin. Each sample is six bytes: four signed axes
(-127 to 127; only the first, steering, is used), a button mask (1 jump,
2 drift, 4 item, 8 laser, 16 look back, 32 camera) and a connection flag (1 =
connected). Input returns to neutral on disconnect, end of input, or 350 ms
without a sample. The reader never starts without the variable, and never on
Android. Keyboard and touch keep working. Source: `app/src/joystick.rs`.

Headless screenshot of any registered screen (no window; needs Vulkan or GL):

```sh
cargo run -p stampede -- --shot home --out docs/local/shots/home.png --size 2400x1080 --ppp 2.625
```

## Linux packages (.deb and AppImage)

Both scripts do a release build of the current tree (shared
`CARGO_TARGET_DIR=~/.cache/twangthang-target`; cargo waits if another build
holds the lock), take the version from the workspace `Cargo.toml`, and write
outside the repo to `~/.cache/stampede-linux/out/` (`OUT` overrides). Re-run
them for each release after bumping the version.

```sh
tools/linux/build-deb.sh        # stampede_<version>_amd64.deb
tools/linux/build-appimage.sh   # Stampede-<version>-x86_64.AppImage
SKIP_BUILD=1 tools/linux/build-deb.sh   # reuse the release binary already built
```

Needs `dpkg-deb`, `dpkg-shlibdeps` (dpkg-dev), Python 3 with Pillow + numpy (icons
are rendered from `tools/icon/`) and, for the AppImage, `curl`. `appimagetool` is
taken from `PATH`, else a pinned, checksum-verified release is downloaded to
`~/.cache/stampede-linux/tools/`. `lintian`, `desktop-file-validate` and
`appstreamcli` are run if installed. Icons are cached in
`~/.cache/stampede-linux/` and re-rendered when `tools/icon/` changes. Desktop
file, AppStream metainfo and the icon sizes live in `tools/linux/`.

```sh
sudo apt install ./stampede_0.1.0_amd64.deb      # installs /usr/bin/stampede
chmod +x Stampede-0.1.0-x86_64.AppImage && ./Stampede-0.1.0-x86_64.AppImage
```

Caveats:

- **GPU and system libraries come from the host.** Neither package bundles
  Vulkan/Mesa/EGL, X11, Wayland or ALSA. The deb Depends on `libvulkan1 | libegl1`,
  the X11/xkbcommon/Wayland client libs and `libasound2t64 | libasound2`, and
  Recommends `mesa-vulkan-drivers` and `xclip | wl-clipboard` (room-code paste).
- **glibc floor.** The binary is built on the dev machine (Linux Mint 22, glibc
  2.39), so the deb needs `libc6 >= 2.39` and the AppImage runs on distros at
  least that new. Build on an older distro (container) for wider reach.
- **Stalled frames (Intel Xe on X11).** With Fifo/vsync the surface acquire can
  block ~1 s per frame. Run with `STAMPEDE_NO_VSYNC=1`; the menu entry has a
  "vsync off" action that does this. It is not the default (it would tear and
  spin the CPU on healthy drivers).
- **AppImage needs FUSE 2** (`libfuse2` / `libfuse2t64`) on the host; without
  it run `./Stampede-*.AppImage --appimage-extract-and-run` (the extract target
  must not be a `noexec` mount).
- The window sets its Wayland `app_id` / X11 class to `org.decented.stampede`,
  matching the `.desktop` file so docks show the right icon.
- Signing is not done for either package; the deb's `Maintainer` is a
  placeholder (override with `MAINTAINER="Name <mail>"`).
- Data lives in `$XDG_DATA_HOME/stampede` (`~/.local/share/stampede`), not
  touched by install or uninstall.

## Android APK (no Gradle)

Needs the Android SDK + NDK (`~/Android/Sdk`), a JDK, `cargo-ndk` and the
`aarch64-linux-android` rust target.

```sh
tools/build-apk.sh                 # release, arm64-v8a
PROFILE=debug tools/build-apk.sh   # unoptimised (slow on device)
ABI=x86_64 tools/build-apk.sh      # emulator
DIAG=1 tools/build-apk.sh          # unstripped .so + debuggable (never ship)
```

Output: `~/.cache/stampede-android/out/stampede_<version>_<abi>.apk` and a
`stampede.apk` symlink. `JOBS` (4), `NICE` (10), `CARGO_TARGET_DIR` (default
`~/.cache/twangthang-target`, shared on purpose) and `OUT` are overridable; the
script warns under 2 GB free.

Signing: `~/.stampede-release/stampede.keystore` if present, else a throwaway
key generated at `~/.cache/stampede-android/debug.keystore`. An APK signed with
the throwaway key cannot be updated in place by a build signed with the real
key: `adb uninstall org.decented.stampede` first.

```sh
adb install -r ~/.cache/stampede-android/out/stampede.apk
adb shell am start -n org.decented.stampede/.StampedeActivity
adb logcat -s stampede:V release-kit:V        # frame times every 5 s; the updater's log
adb exec-out screencap -p > shot.png
adb shell am start -a android.intent.action.VIEW -d "stampede://join#KWTQPM" org.decented.stampede
```

### Notes on the Android port

(Ported from Twang Thang's platform layer.)

- **Package** `org.decented.stampede`, lib `libstampede.so`, activity
  `StampedeActivity` (a NativeActivity subclass: `onNewIntent` -> `setIntent`,
  plus the tilt sensor). `singleTask`, minSdk 24, targetSdk 35. Installs next to
  Twang Thang.
- **Java** (`app/android/java`): `StampedeActivity`, `TiltInput` (tilt
  steering) and `RoomService`. The updater's Java is nostr-release-kit's,
  compiled in by `tools/build-apk.sh`. Every other OS service is a JNI call
  from Rust (`app/src/platform/android.rs`).
- **Orientation**: the manifest allows any (`fullUser`). Menus follow the
  phone's rotation; driving, countdowns and the track designer ask for
  landscape (`Platform::set_orientation`).
- **Links**: join links `stampede://join#CODE` and Keep invites
  `stampede://keep/<host key>/<secret>`. Read from `getIntent()` over JNI at
  start, on resume and every 250 ms, then consumed (`setData(null)`).
- **System Back** is `Screen::back`; Back on the first screen sends the game to the background.
- **Immersive fullscreen**, drawing under the camera cutout; the game reads all
  four cutout insets over JNI and pads by them.
- **Backgrounded**: the surface is dropped and rebuilt, `Ctx::muted` is set, the
  event loop sleeps, the profile is saved. The wake lock is held only while a screen's
  `keep_awake()` is true.
- **In an online room** a silent foreground service (`RoomService`) keeps the
  network up while the game is in the background.
- Permissions: INTERNET, ACCESS_NETWORK_STATE, ACCESS_WIFI_STATE,
  CHANGE_WIFI_MULTICAST_STATE (Nearby play), BLUETOOTH_SCAN, BLUETOOTH_CONNECT
  and BLUETOOTH_ADVERTISE (location and the older Bluetooth permissions instead on
  Android 10 and 11; asked for only when the player turns Bluetooth on),
  VIBRATE, WAKE_LOCK,
  FOREGROUND_SERVICE and FOREGROUND_SERVICE_DATA_SYNC (`RoomService`),
  REQUEST_INSTALL_PACKAGES (in-app updates and More games).

## Releases

A release is the Android APK plus, for x86_64 Linux, an AppImage and a .deb.
The APK goes to three places, and each is a separate step:

1. **Version.** Bump `version` in `Cargo.toml` and
   `qualification/guest/Cargo.toml`, then refresh both lock files
   (`cargo update --workspace --offline` in each). The versionCode is derived
   from the version: major * 1,000,000 + minor * 1,000 + patch.
2. **Build.** `tools/build-apk.sh` from a clean checkout of the version
   commit, with the release keystore in place. Tag that commit `vX.Y.Z`.
3. **GitHub release** `vX.Y.Z`, with the APK attached, and the AppImage and
   .deb built from the same commit (`tools/linux/build-deb.sh`, then
   `SKIP_BUILD=1 tools/linux/build-appimage.sh`). The Linux packages go
   nowhere else. Put each file's sha256 in the release notes.
4. **Zapstore.** `zsp publish` reads `zapstore.yaml`.
5. **In-app updates.** Installed copies and other games' More games screens
   do not read Zapstore or GitHub. They read a signed announcement (Nostr kind
   30063) from the relays in `tools/release/release.json`. Until it is
   published, phones keep offering the previous version:

   ```sh
   tools/release/publish.sh <apk> --version X.Y.Z --notes "..." --dry-run   # checks everything, publishes nothing
   tools/release/publish.sh <apk> --version X.Y.Z --notes "..."
   ```

   The publisher refuses an APK whose signing certificate is not the pinned
   one, a versionCode that does not go up, and any key but the release key
   (`~/.stampede-release/release-key.hex`, never committed). It needs the kit
   checkout at the pinned revision (`KIT`) with `npm ci` run once in its
   `tools/`. At that revision it cannot read the output of `apksigner` from
   build-tools 36 or later: point `RELEASE_KIT_APKSIGNER` at the `apksigner`
   in build-tools 35.

Afterwards, query each relay for the new version. A relay that refused the
event can be sent the same signed event again.

## Developer reference

- [docs/host-migration.md](docs/host-migration.md): what Stampede has of
  Fray's host-migration protocol, and what is still missing.
- [docs/api/](docs/api/): one note per crate (see [Layout](#layout)).
- [llms.txt](llms.txt): a short index of the documents above.
