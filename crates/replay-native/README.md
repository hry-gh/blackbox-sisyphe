# replay-native

Plays a replay recording back in a desktop window, or in a browser on WebGPU,
or WebGL2 where there is none (In a browser, below): play, pause, step and seek, speeds from 0.25x to 8x,
any level, a free camera, or following a player with their HUD and line of
sight. It draws with wgpu and puts the controls in egui. It reads the
recording with `crates/replay-view` and draws it with a Rust port of the draw
list and compositor that the browser viewer ([tools/replay-viewer](../../tools/replay-viewer/README.md))
copies from seeker-mcp, Sophie Wallace's headless BYOND client. On the demo
world its picture matches DreamSeeker's pixel for pixel, and on a real round
it matches the browser viewer's.

Use a 64-bit Rust toolchain. On Windows run

```powershell
cd crates/replay-native
cargo build --release
target/x86_64-pc-windows-msvc/release/replay-native.exe <recording.replay>
```

`cargo build --release --features no-console` builds one that opens no
console window beside its own; it then prints nothing, so `--still`,
`--profile` and `compare.ps1` want the plain build.

On Linux install the development files for GTK 3 and WebKitGTK 4.1
(`webkit2gtk-4.1`, version 2.40 or newer). The chat panel works on Wayland
without XWayland. From `crates/replay-native` run

```sh
cargo run --release -- recording.replay
```

To add **Replay Native** to the Linux application menu, install
`desktop-file-utils`, run `cargo build --release` and run
`./install-desktop.sh` from this folder. It installs the icon and launcher
under `$XDG_DATA_HOME` (by default `~/.local/share`). The launcher runs the
release binary in this checkout. Pass a different executable path to the
script to point it elsewhere.

The viewer also sends the icon directly to Wayland compositors that support
`xdg-toplevel-icon-v1`. Others can match the window's `replay-native` app ID
to the installed `replay-native.desktop` file.

## Opening a recording

Pick **File -> Open file...** in the top bar, or drop a `.replay` on the window. An `http://` or `https://` URL
works in place of the path, and so do **File -> From URL...** and **File -> Browse URL...** (From a URL, below).
Build from this folder so Cargo uses the host toolchain instead of the root
workspace's i686 target. A whole round, its snapshots and its decoded icons
can pass the 4 GiB a 32-bit program gets.

## Controls

- **Play, pause, step:** the buttons, or Space, comma and period.
- **Seek:** the bottom timeline bar holds the full-recording slider on the left
  and a 2-minute fine slider (`+/-1m`) beside it. The -1m, -10s, +10s and +1m buttons jump, as do
  Shift with comma or period (10 s) and Ctrl with them (1 min). The box on the
  right takes a time from the start (`1:02:30`, or `62:30`) or a tick (`t123`,
  or `123`), and Enter lands there. Speed: the speed menu beside it.
- **Free camera:** drag, or hold WASD or the arrows (Shift for faster); PageUp and PageDown change level;
  the wheel zooms from 0.5x to 8x around the cursor. It draws through the
  game's own plane masters, built in (see The free camera's planes, below).
- **`--player-planes`:** for a game with built-in planes, makes the free camera
  draw through a player's own recorded plane masters instead, night vision,
  glasses and all. It has no button: the built-in planes match the game's, and
  the player borrowed is whoever's eye is first on the level.
- **Sound** (browser only): the speaker button mutes, and the
  slider beside it sets the volume; both are remembered. It plays what the followed player heard,
  or with the free camera the nearest player on the level, heard from the middle of the screen.
  Nothing plays while paused or past 2x. A seek plays nothing it skipped, but starts again the loops
  still running then. Reverb (`echo`, `environment`) is not played.
- **night vision:** the button, or `N`, lifts dark areas to a 40% minimum
  light level while keeping colored lights and glowing sprites visible, on both
  the free camera and followed players. `--night-vision` turns it on from the
  command line (and for `--still` and `--timelapse`).
- **Follow a player:** hover a player's mob on the map (it gets an outline and
  a name tooltip at the pointer) and click it, pick a player from the top-bar
  follow menu, or press
  **Players** (`P`) to open a collapsible left sidebar with an always-visible
  player list (its open state is saved between runs). Both are sorted by ckey
  with a search box that matches a ckey, an alias or a mob name. A mob name is
  the one game code gave the mob (`replay_recorder_mob_name`), else the one it
  looks like in the game; the **in-game names** checkbox inside either list
  shows both, as `ckey - given name (in-game name)`, and lets the search match
  either. The camera sits on their eye, and the zoom fits their screen until the
  wheel picks one. The **fit** button gives the zoom back to that fit.
- **Key box:** shows only for a recording made with a ckey key, which names its
  players `anon1`, `anon2`, ... in the follow menu and the export panel.
  Type the server's key and press Enter: the real ckeys replace the aliases on
  screen, and a wrong key prints "wrong key" in red. The key that worked is
  saved (`%APPDATA%\replay-native\data\app.ron` on Windows, `localStorage` in a
  browser, under the browser viewer's own name for it) and tried first on the
  next anonymized recording, so the box stays hidden when it still fits. It
  changes only names on screen: `--follow` and the timelapse command still take
  the alias.
- **stats:** the button opens the stats panel. It shows each stage's time
  (last, p50 and p95), the GPU's time a frame, what the frame drew, the icon
  worker's work, the atlas, process memory (in a browser, the page's own
  WebAssembly memory), and what opening the file cost.
- **chat:** the button shows or hides the chat panel on the right, open by
  default. Drag its edge to resize it. See Chat, below.
- **export:** the button opens a panel (on the desktop and in a browser on
  WebGPU) that saves an `.mp4` clip or timelapse, from either a local file or a
  URL. It takes a time or tick range (with quick buttons like `last 30s`,
  `last 1m`, `+30s`, `+1m`, `+5m`), a camera mode (follow any player from a
  searchable list with their HUD or a custom tile area, or watch a fixed spot
  and level), speed (`0.25x` to `3600x`, presets from `1x` clips to `120x`
  timelapses), frame rate (`15` to `60` fps), pixel scale (`0.5x`, `1x`, `2x`),
  quality, and visual toggles (`night vision`, `maptext`, `particles`, `player
  planes`). See Clips and timelapses, below.

The command line takes what the browser page takes in its URL, with the same
meaning: `--browse <url>`, `--tick N|last`, `--ms`, `--rect x0,y0,x1,y1`, `--z`, `--follow`,
`--zoom`, plus `--tile` (the world's `icon_size`, for a recording from before
format v4, whose header does not hold it; 32 by default), `--paused` (start paused on `--tick`) and `--stats`
(open the stats panel).

## From a URL

The command line's file, the page's `?replay=`, or **File -> From URL...** (Enter
opens it) can name a recording on a web server. Both builds play it while it downloads and
follow a round that is still being recorded, with the old page's rules
(`tools/replay-viewer/download.mjs`, here `src/download.rs` and `src/web/download.rs`):

- **While it downloads:** reading in takes each chunk as it arrives, and playback that reaches
  the end of what has arrived waits there. The timeline bar says how far the download is (a percent,
  or MB when the server sends no length).
- **A round still being recorded:** once reading in has caught up with the first response and
  found no End record, the viewer asks the server every second for what was appended
  (`Range: bytes=<received>-`). The timeline bar says `live` once more came, and
  `waiting for the server` after a minute of nothing (polling goes on, every 10 s). The **Live**
  button, shown then, jumps to 3 s behind the newest tick and plays. The End record stops the
  polling. `--tick last` starts on the newest tick once reading in has caught up.
- **Browsing a replay server:** **File -> Browse URL...** (or `--browse <url>`
  on the command line, `?browse=<url>` in a browser) fetches an nginx `autoindex`
  directory listing and lists its `.replay` files and subdirectories with
  modification times, sizes, a filter box, and **Newest** / **Name** sorting.
  A bookmark dropdown includes `https://replays.monkestation.com` and
  `https://replays-grid.monkestation.com` by default, and **Save** / **Remove**
  saves extra server roots in app storage / `localStorage`. Clicking a
  subdirectory opens it (**Up** returns to the parent); clicking a round opens
  it in the viewer and updates `?replay=` in a browser. The last browsed
  directory URL is remembered between runs, and `401 Unauthorized` uses the same
  HTTP Basic auth prompt and saved credentials as **From URL**.
- **HTTP auth:** the **From URL** prompt has an **HTTP auth** option for a
  username and password (HTTP Basic auth), sent on both the recording and its
  icon pack. Opening a URL that answers `401 Unauthorized` (from **From URL**,
  the command line, or `?replay=`) opens a login prompt and retries. Checking
  **Remember for \<domain\>** saves the credentials for that host once the
  server accepts them (in the same app storage / `localStorage` as the ckey
  key) and reuses them on later opens; **Forget** in the **From URL** prompt
  clears them.
- **Hosting:** the server has to answer `Range` requests and never cache or compress the file,
  and send CORS headers when the page is on another origin (allowing `Authorization`
  in `Access-Control-Allow-Headers` when behind HTTP auth):
  [Hosting recordings](../../tools/replay-viewer/README.md#hosting-recordings) has Caddy and nginx settings that do.
  A server that ignores `Range` still plays a finished recording; a live one then stops where
  the first download ended, with a warning.
- **Read-in cache (desktop):** a URL's recording is cached once it has all downloaded and been
  read to its End record. The next open of the same URL uses that cache straight away when the
  server's `Content-Length` and `ETag` (or, with no `ETag`, `Last-Modified`) still match what it
  sent then; the bytes still download, and a seek past what has arrived waits for them. When
  they are all in, they are checked against the cache's key, and a mismatch deletes that cache
  and says to open the URL again.
- `--still` and `--timelapse` on the command line take a file on disk only; the
  window's **export** panel works on a URL too, on both the desktop and the
  browser page.

The address bar keeps up with the page: **File -> From URL...** puts `?replay=<url>` there (and
drops the other parameters, which belonged to the old round), and opening a file the page was
given clears it.

## Clips and timelapses

```powershell
replay-native <recording.replay> --timelapse out.mp4 --follow anon3 --rect 0,0,18,14
```

Draws a frame every `--timelapse-speed` / `--fps` game seconds (60 and 30 by
default on the command line: one frame every 2 s; `1x` in the window's **export**
panel for a clip) from `--tick` to `--until` (a tick number or `last`, the
default). Frames whose composed draw commands and atlas uploads did not change
(`Composed::same_picture`) skip GPU execution and readback and reuse the last
rendered frame. A frame over 4096 px a side (before or after scaling) is
refused.

- **On the desktop:** pipes raw RGBA frames into `ffmpeg`, which has to be on
  PATH, encoding H.264 `yuv420p` with `+faststart` (CRF 18 / 23 / 28 by quality).
  For a local file on disk, the **export** panel runs on a background thread
  with a second copy opened from the read-in cache (never saving one), so
  playback carries on; for a URL recording, it pauses playback and drives the
  already-open replay and icon workers while showing a live preview.
- **In a browser (WebGPU):** encodes faster than realtime through WebCodecs
  `VideoEncoder` (H.264 `avc1`, hardware-accelerated where the browser offers
  it) in an uncapped async loop that batch-prefetches ticks from the replay Web
  Worker while rendering and encoding, then muxes a `+faststart` `.mp4` header in
  Rust (`src/mp4.rs`, using `shiguredo_mp4`) and downloads it with the encoded
  chunks as a `Blob`.
  Unavailable on the WebGL2 fallback renderer.
- **Stopping early:** **Stop & save** finishes and saves the frames drawn so far
  as a shorter video; **Cancel** aborts and discards it.

Each frame builds the ticks since the last one, at most the five a seek
builds, so glides land as they do after a seek. Decoded icons past 1 GiB drop
to the ones the current frame uses. Round 19501 (417 MB), following one player
for 25 game minutes, 2026-11-11: 773 frames in about 21 s after a 3.7 s open
from the cache (27 ms a frame, 5 ms of it the ticks built for glides), held
icons 512 to 559 MiB.

## What it draws, and what it does not yet

Drawn: turfs, objs and mobs with their overlays, underlays and `vis_contents` (`/image` members included);
the followed player's images, HUD and line of sight; every appearance rule
seeker's draw list applies; icon state animation, glides, `animate()` and
flicks; plane masters as their own surfaces, relays and render targets,
KEEP_TOGETHER groups; all six blend modes, color matrices and transforms; all
14 filters (blur, outline, drop_shadow, bloom, motion_blur, radial_blur,
angular_blur, wave, ripple, alpha with MASK_SWAP, displace, color in all four
spaces, rays and layer), on planes, groups, relays and single icons, and
animated by `animate()`.

### The free camera's planes

A tgstation-family game draws its map through plane masters and relays that
each player's HUD puts in `client.screen`. The free camera follows nobody, so
`src/planecube.rs` builds that set itself, as a player standing on the level
shown with default settings has it: no field of vision, ambient occlusion on,
emissive bloom 2, light cutoff 0, and on Monkestation lighting bloom 100. Of
the borrowed player's screen it keeps only the parallax below plane 0, and
turns the parallax backdrop white when there is any, as the game does. That
parallax stays put on screen while the camera pans. With either set of planes,
the backdrop and the invisible object that catches clicks can extend past the
edges of a zoomed-in view without moving the map. A level that open space shows
below the shown one gets its own copy of the planes, shrunk by 0.965 a level,
as in the game.

The built-in planes also stand in when a tick has no screen recorded at all
(nobody online), followed or not. A game without a table keeps drawing through
a borrowed player's screen. The tables, by the codebase name the recording's
header carries:

| Name | Copied from |
|---|---|
| `monkestation` | Monkestation master at `2147412a4a3` |
| `tgstation` | tgstation at `2fcccb1e599` (`tools/replay-viewer/cubes/tgstation.mjs`); OculisStation's matches, and crimson-grid records under this name too |

Checked on round 19788 at tick 20000, against five players' recorded screens:
all 87 plane masters and relays match on name, plane, layer, blend, flags,
render target and source, color, transform and filters. Two kinds of difference
remain, and both are the player's own. One is their settings (one player with
a light cutoff of 30, one with bloom off). The other is the light cutoff
filter pair the game adds even at 0, where it changes nothing. A Monkestation
recording from before its plane rework (`aa8051322e7`, 2026-11-22) uses other
plane numbers, and the free camera draws it wrong through these; use
`--player-planes` (or the page's player planes box) for one.

With player planes on, a borrowed screen draws a lower deck only when its
player's eye is on that level; anyone else's has it shrunk or hidden. So on a
level whose turfs sit below the table's lowest plane, and that the borrowed
player's eye is not on, the built-in planes stand in there too.

Maptext draws in the game's own fonts (the recording carries them) with the
map control's stylesheet for the games `replay-view` knows (`src/game.rs`:
tgstation and Monkestation), inline `\icon`s included. Particles are simulated
from the settings the recording holds. A tile's objs and mobs that tie on
plane and layer draw in BYOND's own order. Flicks play on turfs and images too.

Not yet:

- `tools/replay-viewer/cubes/`: a tick with no recorded screen draws flat, as
  the browser does for a game it does not know
- Pixel comparisons on Linux and on other GPUs

## Chat

The chat panel shows the last 200 lines up to the tick on screen: the followed
player's own chat log, or on the free camera the lines everyone could read. All three viewers
use the same HTML and CSS (`web/chat.mjs`, `web/chat_panel.css` and `web/chat.css`).
The desktop builds carry the three files inside the executable.

- On Windows, `wry` puts a WebView2 child window over the egui panel.
  BYOND 516 draws its own chat with the same engine.
- On Linux, WebKitGTK draws into a GTK offscreen window. egui copies the
  picture into the panel whenever it changes. Drag to select text or double-click a
  word, then press Ctrl+C to copy it. Scroll with the wheel, a trackpad or
  by dragging with the middle mouse button. Drag a selection past the top or
  bottom edge to scroll while selecting.
- In a browser the chat is an `aside` on the page over the same panel.

The replay worker sends the chat it has read with each progress message.
`src/chat.rs` keeps a copy and updates the page when the feed, its title
or its last line changes.

What it copies from tgui's renderer (`tgui-panel/chat/renderer.tsx`):

- A line the game sent as text shows as text: a `<b>` in it shows as typed.
  Only a line sent as HTML is parsed.
- The same message again within 5 seconds, among the last 5 shown, adds an
  `x2`, `x3` badge to the first instead of a new row.
- The view stays at the bottom as lines come in, unless it was scrolled up more
  than 24 px.

A message's HTML goes into the page whole, the way tgui does it with
`innerHTML`: the game's `to_chat` output is trusted, so a tag or attribute in it
is not filtered, and a recording made by a server that puts script in a message
runs that script in the viewer. Three things are still changed. A link does
nothing when clicked. An `<img>` is kept only as a chat picture the recording
holds, drawn from its icon as an inline PNG, or as an inline PNG already in the
message; any other image is removed, so nothing is fetched from the web. The
desktop page also carries a Content Security Policy that blocks every load but
`data:` images.

The time of a message shows when the pointer rests on it, since tgui has no
timestamp and one in front of a boxed message would sit on a line of its own.
The page also copies tgui's `reset.scss` box sizing, heading sizes and table
cells, and sets the root font size to tgui's 12px, which the `rem` sizes in
`chat.css` count in.

Not copied: tooltips (`data-component`), `.linkify`, the player's own
highlight settings, chat tabs, and the option to turn colored names off. An obj
or mob picture (`\icon` of an atom, not of an icon file) is left out of its
line.

On Windows and in a browser the panel hides while a menu is open. The stats
or export window dragged over it goes under it. On Linux egui draws menus
and windows over the chat.

To check the Linux panel in a Wayland session, run
`GDK_BACKEND=wayland cargo test chat_paints -- --ignored`. The test reads back
the pixels egui gets for a message, a picture that arrives later and a scroll
to an older part of the message at a different panel width. It also checks
that selected text stays highlighted and copies across a feed update.

The browser page runs the copy of `chat.mjs` that `wasm-bindgen` puts in
`web/pkg/snippets/`, so a change to it reaches the page only after
`build_web.ps1`, like any other change here (Deploying, above).

## The read-in cache

Opening a recording reads every record of it in, which takes most of 20 s for
a whole round. The first open saves what reading in built (the tick list, chat,
resources and the snapshots seeking restarts from) under
`%LOCALAPPDATA%\replay-native\cache\` (`$XDG_CACHE_HOME` or `~/.cache`
elsewhere), and the next open of the same file loads it instead.

- **Key:** a hash of the whole file, of replay-format's and replay-view's
  sources (`build.rs`), and of the cache's format version. A changed byte, or a
  fix to how a recording is read, gives a new key, so a cache never shows what
  other bytes or other code made.
- **Files:** one folder per recording: an index, the resources, and one file
  per snapshot, each postcard compressed with zstd, frame checksums on.
  Snapshots load on a thread of their own, nearest to the tick last asked for
  first, and a seek waits for its snapshot rather than reading forward from a
  farther one.
- **Trust:** a file that fails to load, for any reason, deletes that
  recording's cache, and the recording is read in again. The stats panel says
  why.
- **Size:** 10 GiB for the whole folder; past that the caches opened longest
  ago go. `--no-cache` reads in and saves nothing, and keeps no icons from a
  URL's icon pack either (A round with an icon pack, below).

Only a read-in that reached the end of the file is saved. A recording opened
from a URL is found by its URL instead, under `urls\` in the same folder (From
a URL, above). A browser has no read-in cache.

## A round with an icon pack

The recorder, when its start call names a pack
([Recording into the icon pack](../replay-recorder/README.md#recording-into-the-icon-pack)), and
`replay-dump repack --share-icons` afterward
([Sharing the compiled icons between rounds](../replay-recorder/README.md#sharing-the-compiled-icons-between-rounds)) can
put a round's compiled icons into an icon pack, one file many rounds share. A
round can hold some of its compiled icons inline and the rest in the pack, and
the viewer takes each as it comes.
The round's header names the pack, and the viewer looks for it:

- **On the desktop:** in the recording's own folder. `--still` and the
  timelapse look there too, and print the path when it is missing.
- **From a URL, either build:** the pack's name resolved against the
  recording's URL, so serve it from the same folder. Each icon is one `Range`
  request for exactly its bytes. Icons in the current view go first, even
  when a pan brings an already queued icon on screen. The worker finishes
  the icon it started, then uses the latest view to pick the next one.
  It counts a missing sprite as one tile until it knows the size. Icons
  around the view can still load in the background. A server that answers the
  first request with the whole pack (no `Range` support), or refuses it (a
  cross-origin server that will not take the header), has the whole pack
  downloaded once and read from memory instead. Do not let the server compress
  the pack: a range counts bytes on disk. When it does not load, a banner under the top bar
  says so and the stats panel has the error.
- **Icons kept for next time:** each icon read from a URL's pack is also saved
  in one cache file, found by its SHA-256, so the next visit or run asks the
  host for none it already has, and a round whose pack is gone still draws
  them. A pack file or a dropped file is not copied, since it is already on
  this machine. The browser keeps `icon-cache.bin` in the page's private file
  system (cleared with the site's data), and the desktop keeps `icons.bin`
  beside the read-in cache's folder (`--no-cache` skips it). The file is
  emptied and started again when it passes 512 MiB. One tab or viewer holds it
  at a time; another runs without it, and says so on the console or standard
  error. A flipped byte shows as a hash mismatch and the icon is asked for
  again.
- **A dropped or picked file:** the page cannot see the folder, so a banner under the top bar
  says which file to drop. Dropping a file whose name does not end in `.replay`
  while such a round is open hands it over as the pack (on the desktop too),
  and every icon that failed is asked for again.

The icon worker checks each icon's SHA-256 when it reads it from the pack.
Without the pack, the round plays with its compiled icons
drawn as failures.

## In a browser

The same viewer, compiled to WebAssembly, on a page. It draws with WebGPU
where the browser has it: Edge, Chrome and Firefox 141 or later on Windows.

Where WebGPU is missing, has no graphics adapter, or is a software renderer
(`isFallbackAdapter`), or with `?webgl` in the address, the page draws with
WebGL2 instead and says so in an amber row above the controls. That path is a
fallback, with no speed measured. WebGL2 has no storage buffers, so the arrays
the shaders index (sprites, color steps, filter passes, blur taps) go in
`Rgba32Uint` textures, and surfaces and particle icons have two layers, since
a one-layer texture is a flat one that the shaders' array bindings cannot read
(`gpu/table.rs` and the `_tables_gl.wgsl` files). On any OpenGL device, WebGL2
or a desktop's, sprites drawn with a linear filter mix their four texels in the
shader (`gpu/sprite_linear_gl.wgsl`), where everything else uses the GPU's
sampler: naga's GLSL output refuses one texture read through two samplers, and
the atlas already has the particles' one. `data-renderer` on the
body is `webgpu` or `webgl2`. A browser with neither draws nothing and says so;
one with only a software WebGPU uses it.

Round 19837 at tick 60000, following one player (65 filter passes), drew the
same on WebGL2 in Firefox as on WebGPU in Edge, at most 1 of 255 apart, and
Edge's software WebGL2 left 3 of 885,920 pixels more than 16 apart (2026-12-08).
That leaves out the top and bottom 64 rows, where the WebGL2 page's shorter map
moves the HUD. Other rounds and moving frames are unchecked.

```powershell
pwsh -NoProfile -File crates/replay-native/build_web.ps1   # into web/pkg/
python tools/replay-viewer/serve.py crates/replay-native/web 8765
```

Then open `http://127.0.0.1:8765/`, and press Open or drop a `.replay` on the
page. `build_web.ps1` needs `wasm-bindgen-cli` at the version `Cargo.lock`
pins, and clears `RUSTFLAGS`, which would replace `.cargo/config.toml`'s
`+simd128`. The page and its icon are `web/index.html` and `web/icon.png`;
`web/worker.js` starts the workers.

- **URL:** the command line's flags as parameters with the old page's names:
  `?replay=<url>&browse=<url>&tick=&ms=&rect=&z=&follow=&zoom=&tile=`, and `paused`,
  `stats` and `night-vision` with no value. A bad value fails the way the
  command line's does.
  `?replay=` plays while it downloads, and `?browse=` opens the round browser at
  that directory URL (From a URL, above).
  `?follow=` takes an alias or, with `?unseal=`, the real ckey, followed once the
  server opens its alias.
- **Workers:** the replay and icon workers run in Web Workers here, each with
  memory of its own, so the page, the replay worker and the icon worker each
  get the 4 GiB a WebAssembly memory can hold. Each opened file gets a new
  replay worker. Messages cross as postcard bytes; a World carries only the
  appearances the page has not been sent yet (`wire.rs`). The file itself
  never crosses: the replay worker reads the dropped or picked `File` a chunk
  at a time, and the page never holds it.
- **For a script:** the page's body carries `data-ready` (1 once the picture
  is complete), `data-read-in` (1 once reading in is over) and `data-map`
  (the map's place on the page, `x y w h` in CSS pixels), and the tab's title
  names the open file.

### Building and hosting the web viewer

Build `web/pkg/` with `./build_web.sh` (Linux/macOS) or `pwsh -NoProfile -File build_web.ps1`
(Windows), or download the prebuilt `replay-web` bundle from CI / GitHub Releases. `web/pkg/` is
not committed to git.

Serve `web/` as static files with `Cross-Origin-Opener-Policy: same-origin` and
`Cross-Origin-Embedder-Policy: require-corp` on every response (cross-origin isolation for OPFS;
`web/_headers` sets these for hosts that read a `_headers` file).

A recording on another origin needs `Access-Control-Allow-Origin` on its
answers ([Hosting recordings](../../tools/replay-viewer/README.md#hosting-recordings)). This viewer
fetches the whole file in one request, so the parts of that section about
`Range` requests do not apply.

Measured on round 19337 on this machine (RTX 3080), Edge 155 headless and
Playwright's Firefox 153 shown on screen (headless, it gets no adapter),
following `atomicgalaxy`, 2026-10-31:

| | Edge | Firefox |
|---|---|---|
| first picture | 2.0 to 2.9 s | 5.1 s |
| read in | 21 to 30 s | 73 s |
| a jump to the middle, drawn | 1.4 to 2.7 s | 4.8 s |
| longest frame during that jump | 270 to 330 ms | 200 ms |
| the page's memory, start, read in, after the jump | 114, 261, 406 MiB | |
| rebuilding a World from the worker's bytes, p95 | 0.9 ms | |

The long frame at a jump is a first-time cost: each later jump stalls less
(Edge 271, then 125, then 21 ms over three), and every stage the page times
stays under 30 ms, so it is new GPU work (pipelines, atlas uploads), not
traced further. A tick 15000 picture paused on the page (`zoom=1`, the map
sized to the rect) matched `--still`'s exactly, 0 of 291,840 pixels different,
in both browsers; that check was run by hand with Playwright, no script here.

## How it fits together

Data moves one way, each stage a plain function of the one before:

1. **The replay worker** (`source.rs`, the browser's `worker.mjs`) owns the
   `replay_view::Viewer`: reads the file about 20,000 records a step (whole chunks), and between
   steps answers the newest request for Worlds. Only the newest is kept. It
   never decodes icons; it hands icon files' bytes to the icon worker. A
   worker (`worker.rs`) is a loop of bounded steps: on the desktop a thread
   runs it, in a browser a Web Worker (`web/worker.rs`), which lets messages
   in every 50 ms. The read-in cache's path is desktop only and stays a
   plain thread.
2. **The icon worker** (`icons.rs`) decodes what the World on screen lacks,
   visible icons first, with replay-view's own decoder, so an icon that takes
   seconds to rebuild holds up only its own sprites. It reads icons out of the
   icon pack, when the round has one, as it needs them.
3. **The World** (`world.rs`, `replay_world.mjs`) is one tick inside a
   rectangle, copied out of `State`: turfs, atoms, what `vis_contents` pull in,
   the appearances they use (converted once, shared by pointer), animations,
   flicks, images, the screen and the followed player's View.
4. **The draw list** (`drawlist.rs`, `map_types.rs`, `anim.rs`, `glide.rs`,
   `sight.rs`, `sheets.rs`) runs on the UI thread, built for each new tick and
   again every frame while an `animate()` or a flick plays.
5. **Compose** (`compose/mod.rs`, `compose.mjs`'s `walk`) turns the draw list
   into sprite instances and a list of GPU operations: clear a surface, draw a
   run of sprites with one blend mode from one texture, or run a filter's
   pass over a rectangle of a surface. Each family of filters is a file in
   `compose/filters/`, a port of the seeker file of the same name; they
   decide the passes and the box each one grows the image to, and never
   touch the GPU. Filtered sprites, filtered KEEP_TOGETHER groups of plain
   sprites, and render_source chains that end in a plain sprite are packed
   side by side into shared lane surfaces (`compose/lanes.rs`) instead of
   taking a frame-sized surface each, and a plain plane under a plain relay
   draws straight into its parent. Surface operations are scheduled by
   their read/write dependencies, keeping draw order within each surface.
   Merging each surface's work into one pass keeps more surfaces alive at
   once, so a frame whose surfaces would take over 1 GiB keeps the walk's
   order instead: more passes, a fraction of the surfaces. The limit is
   `SURFACE_BUDGET` in `compose/mod.rs`. At 1 GiB it also catches an everyday
   view: on round 19788, zoom 1, free camera over the station, a 3400x1350
   window, the merged order needs 142 surfaces (about 2.8 GB), and the walk's
   order costs 39 ms a frame against 33 ms (GPU 9.8 ms against 8.3 ms;
   2026-12-04, RTX 3080). Raising the limit to 3 GiB keeps that view merged
   and falls back only below about zoom 0.9 there, but a zoom then holds up to
   about 6 GB, since the old and new surfaces are both alive while the frame
   changes size.
   `Composed::same_picture` lets video export skip GPU work and readback when a
   frame changed nothing; `Composed::required` with `Frame::fit` gives the
   frame a render source needs, which playback does not use yet.
6. **The GPU stage** (`gpu/`) runs them. It holds no BYOND rules and knows
   nothing about egui; the window wraps it in a paint callback and `--still`
   drives it with a device made without a window. Every texture is
   `Rgba8Unorm`: BYOND blends raw color values. Icons sit in one 2D texture
   array (`gpu/atlas.rs`); surfaces are frame-sized, one texel a map pixel, and
   only the final blit scales the picture to the window. A filter's pass is
   one fragment shader from `gpu/passes/` over a rectangle, reading the
   surface it filters, maybe a second image (a surface or an atlas layer) and
   a block of numbers; each shader file says which numbers it reads. The
   pipelines are made the first time a frame needs them. Uploads are staged
   into the frame's own command buffer. Sprite draws bind only the texture
   they sample, and consecutive compatible filter instances share a draw. The
   finished picture is copied into a reused output texture, which `Blitter`
   draws to the window.

`--still` and the timelapse draw with no window through `offscreen.rs`: the
recording opened whole, and the draw list, compose and GPU stages above run
once a picture and read back. A picture over 2,048 px a side is drawn in
pieces of that size and put together: every surface is the frame's size, and
how many a frame takes follows the World, not the frame (round 19501's whole
map took 104 at tick 60000, far past a 10 GB card in one 8,160 px frame).
Each piece draws 256 px past its edges and crops them away, so a filter that
reads its neighbors sees what one frame would. Drawn whole and in 16 pieces,
that map's picture differs by at most 1 of 255 in 52 pixels, none on a
piece's edge; one frame drawn twice differs by the same 1 of 255, in 29
pixels of a smaller picture.

Each ported file names the seeker or viewer file it came from at its top, so a
fix upstream means comparing one JavaScript file with one Rust file.

## Differences from seeker

What the port does not do, or does another way. Everything else follows the
vendored copy (`tools/replay-viewer/vendor/seeker`, upstream `2c4f55b4`).

- **TOPDOWN_MAP and SIDE_MAP only.** The world's `map_format` comes from the
  recording's header, and ISOMETRIC_MAP draws as TOPDOWN_MAP. SIDE_MAP's
  order is `map_types.rs`: DreamSeeker's two `SIDE_MAP` passes, each cluster of overlapping
  things ordered by a graph sort of `pair`'s rule. It is not seeker's
  `sideMapPass`, so on a SIDE_MAP recording this viewer and the browser one
  can draw different orders. tgstation-family games use SIDE_MAP when they
  set it (crimson-grid does, Monkestation does not). Nobody has checked a
  KEEP_TOGETHER obj whose overlays overlap against DreamSeeker under this sort
  ([Checking it](../../tools/replay-viewer/README.md#checking-it)).
- **An unseen tile under SIDE_MAP** with `SEE_BLACKNESS`, or `SEE_PIXELS`
  alone among the `SEE_*` bits, draws as under TOPDOWN_MAP: the cover, and
  with `SEE_PIXELS` the tile's things. DreamSeeker lists none of its things
  there and the cover draws nothing. tgstation
  sets neither flag.
- **Square tiles only.** An `icon_size` that is not square is refused, in both
  viewers.
- **Areas draw, but do not light.** An area's look (weather, base lighting
  overlays) draws on each of its cells before the turf, from format v8 on. Its
  `luminosity` is not read, so every tile counts as lit, as the browser has it.
  `animate()` and `flick()` on an area, and an image on an area, are not drawn.
- **No secondary map controls** (screen objects on another map are left out).
- **Maptext is close to DreamSeeker's, not the same.** Its own rasterizer
  (fontdue and skrifa) draws a game's pixel fonts glyph for glyph like the
  browser viewer; the two differ only at the corners of `-dm-text-outline`
  (30 pixels on the player scene), and this one outlines an inline icon, as
  DreamSeeker does. Text whose lines differ in `line-height` lands apart: on
  round 19501 at tick 20880, following `anon3`, Monkestation's two-line
  screentip (the second line in `.subcontext`, `line-height: 0.75`) puts its
  first line about 2 pixels higher here than in the browser (1,413 pixels
  differ, all in it). Which one DreamSeeker matches was not checked. The same
  round at tick 20000, with a one-line screentip, differs in none. Text in the client's default font uses a stand-in font and
  will differ. A game `replay-view` does not know gets no stylesheet, so text
  naming only a class falls back to the default font. Links and the server's
  "how big is this text" request are not used.
- **Particles cannot match a player's.** Each client rolls its own; the
  recording holds the settings only. A seek simulates the set afresh from as
  far back as a particle out now could have been born, seeded from that start,
  so one moment shows the same particles every time, though not the ones
  playing up to it showed. A color matrix as a particle's `color` is ignored,
  as seeker does.
- **Filters:** no half-resolution blur (`quality.blurScale`, which seeker uses
  on phones), no heat haze (`haze.mjs`, which the replay page never turns
  on), and `filterGrowth` only as SIDE_MAP's drawn box (`map_types.rs`), not
  for `incremental.mjs`. Alpha masks use the owner's nominal bounds rather
  than recentering on earlier filter growth. HSL conversion guards the
  saturation denominator at black and white; the separate HCY conversion is
  unchanged. Animation blends filters between steps, pairing them by kind
  and name, and parallel chains add numeric filter changes. BYOND pairs
  unnamed filters by an ordinal byte the recording does not hold, so two
  unnamed filters of one kind both pair with the first.
  A blur reads its kernel's taps one by one, where
  seeker reads two taps with each linear sample. On the filters fixture
  (below) the two pictures differ by at most 2 of 255, in 3,621 of 460,800
  pixels; that was not traced to a filter. The blur and outline plans are in
  `compose/filters/kernel.rs`, and a test holds their numbers to what seeker's
  `kernel.mjs` prints.
- **No `client.dir` or `client.color`.** The recording holds neither, and the
  browser passes neither.
- **The draw list is built whole**, not tile by tile as `incremental.mjs` does;
  it costs well under a millisecond on a busy view (Speed, below).
- **One texture array for every icon,** where seeker binds up to four page
  textures and copies cells into atlases of its own. A state's cells are
  uploaded together the first time it is drawn; a layer drawn from longest ago
  is emptied when the array is full. A cell bigger than a layer draws nothing
  and is counted as a failure.
- **DMI frame selection does not allocate a timing vector.** Loop, rewind,
  flick and boundary timing rules are unchanged.
- **Glides preserve remaining displacement across retargets** and use the
  appearance's speed/long-glide rules. A glide with no `glide_size` speeds up
  over a run of moves, and a seek replays only the 4 ticks before it
  (`SEEK_GLIDE_TICKS`), so just after a seek such a glide can run at another
  speed than in steady play.
- **Sight is BYOND's line of sight:** opaque turfs and atoms block it, with
  `SEE_THRU`, corner fill and the view's margins.
- **The renderer has more than playback feeds it.** Client color and
  redrawing only animated atoms (`drawlist::reanimate`) are in the code,
  behind `#[allow(dead_code)]`, and nothing here runs or checks them. The
  recording holds no client appearance. Pixel-accurate picking
  (`compose/picking.rs`) is used for hovering a player's mob.
- **Surfaces are cleared whole,** where seeker clears only the box drawn into.
  That also rules out seeker's bug where an old frame showed through a reused
  surface.
- **wgpu's rows run top-down,** where WebGL's run bottom-up. Compose turns a
  surface's rectangle over when it packs the instance, so the shader has no
  `UP` flag.
- **Clearing outside a box** is four strips drawn with a plain overwrite, not
  scissored clears.
- **An icon whose sheet is over 4096 px** draws here; the browser leaves it out
  (`frame.rs`'s `MAX_SHEET`). `--still --browser-sheet-limit` leaves it out too,
  for comparing the two.
- **Following a player** with no tile (in the lobby) leaves the camera where it
  was, as the page does.

## Checks

Each one is one command. Pictures land in `tools/replay-viewer/out/`.

- **The demo against DreamSeeker:**
  `pwsh -File tools/replay-viewer/check_demo.ps1 -Native` records the demo
  world under a hidden DreamSeeker and compares `--still`'s picture with
  DreamSeeker's own. 0 of 50,176 pixels differ. Leaving out the atoms' pixel
  offsets makes 672 differ; leaving out the tint makes the tinted tile's 480
  differ, and leaving out areas makes the four tiles under the area's
  half-faded overlay differ in 576.
- **SIDE_MAP order:** `check_demo.ps1 -Scene side -Native` is the same check on
  `crates/replay-recorder/test/side`, a SIDE_MAP world. 0 of 50,176 pixels
  differ. Drawing it as TOPDOWN_MAP makes 236 differ, and leaving out the atoms'
  bounds makes 144.
- **Fade timing:** `check_demo.ps1 -Scene anim -Native` draws an `animate()`
  fade at four moments inside one tick and checks each against DM's own timing
  (`check_fade.py`). Leaving the animation out fails it.
- **Against the browser:**
  `pwsh -File crates/replay-native/compare.ps1 <recording> <tick> <x0,y0,x1,y1> [-Follow ckey] [-Z level] [-Ms n] [-SheetLimit] [-Maptext]`
  takes Edge's picture of the page (`?still&maptext=0`) and
  `--still --no-maptext`'s, on the free camera both through the borrowed
  player's planes (`?cube=` and `--player-planes`), and compares them past 16 of 255 a
  channel. `-Maptext` draws text on both sides. On round
  19501 following `anon3` at tick 20000, 0 of 291,840 pixels differ (with
  `-SheetLimit`). Drawing plane masters' children without their surface,
  leaving out relays, drawing KEEP_TOGETHER groups member by member, or
  leaving out the filters each breaks the comparison. It also fails when the
  page's own shader for a filter did not compile (the page then draws the
  picture without that filter and would match a viewer that draws none), and
  when the two viewers' notes about filters they skipped differ.
- **Maptext and flicks against the browser:** on
  `crates/replay-recorder/test/player/player.replay` (made by
  `run_player.ps1`), `compare.ps1 <it> 24 0,0,8,6 -Follow anon1 -Maptext`
  differs in 58 pixels of the text: the outline's corners and the inline
  icon's outline. The rest of what differs, an 8-pixel strip down the right
  edge, differs without text too (`client.pixel_x`).
  The scene's `flicks` stage (tick 55 there) flicks a turf and an image:
  `compare.ps1 <it> 55 0,0,8,6 -Follow anon1` and the same at tick 63, after
  them, both differ in 0 pixels, and tick 55 differs from tick 63 on just
  those two.
- **Every filter:** `check_demo.ps1 -Scene filters` records
  `crates/replay-recorder/test/filters`, 48 objs on a floor, one for each filter
  type and each variant (flags, color spaces, a mask or map from an icon or a
  render target, a relay, a KEEP_TOGETHER group, an `animate()` of a wave and an
  outline), and runs `compare.ps1` before the animation, four ticks into it and
  between two ticks. 0 of 460,800 pixels differ past 16 each time, and the most
  any differs by is 2 of 255. `filters.json` there names each case's tile,
  counting from 1. DreamSeeker is no reference: the hidden one draws no
  filters. Both viewers keep pure black and white through an HSL color
  filter, as DreamSeeker on a graphics card does; clearing them in either one fails
  the `color_hsl` tile by 160 pixels.
- **The cache:** replay-view's `a_cached_viewer_answers_like_a_fresh_one`
  (`crates/replay-recorder/run_playback.ps1` runs it, with the `cache` feature)
  adds a cached read-in's snapshots out of order, with seeks forward and back
  between them, and checks each seek restores from the snapshot it should and
  that the map, every frame answer, chat, pictures and resources match a fresh
  read-in, and that appearance bodies are shared again.
- **Speed:** `replay-native <recording> --profile` runs the phases
  `tools/replay-viewer/profile.py` runs (open, a seek to the middle, 20 s at 1x,
  20 s at 8x) with vsync off, then a pass over 20 ticks and every level, twice,
  and prints what each stage cost. `--follow` picks who it follows.
- **Unit tests:** `cargo nextest run` here: frame timing, `screen_loc`, easing
  and blending, the blur and outline plans against what seeker's
  `kernel.mjs` prints for the same sizes (without the `f32` rounding in the
  middle of its arithmetic the blur test fails), that a World sent to the
  page resends an appearance id bound to a new look, the order compose
  schedules surface operations in, maptext's markup and CSS parsing, a
  recorded particle set read back, and a seek showing the same particles from
  wherever it started.

## Speed

Monkestation round 19337 (325 MB, 137,203 ticks), measured 2026-10-29 on this
machine (NVIDIA GeForce RTX 3080), following `atomicgalaxy`, a busy player
(5,400 entries in view), with every filter drawn. The native side is two
`--profile` runs, one read in fresh and one from the cache. The browsers are one
`profile.py` run each, with `--params 'maptext=0&follow=atomicgalaxy'` so they
draw what this does. Edge draws with software WebGL. Other programs were
running (OBS, Discord), and the same native run varied by about 25% from one
try to the next.

| | native | Edge | Firefox |
|---|---|---|---|
| read in | 19.8 s in the window; 0.5 s from the cache, every snapshot loaded 3.2 s later | 41.0 s | 66.1 s |
| a jump to the middle | the tick in 0.8 s, drawn in 1.3 s (1.3 s and 2.3 s from the cache) | 3.5 s | 5.2 s |
| 1x | frame p95 14.6 to 16.4 ms, 73 to 78 frames a second | 3.8 frames a second | 56 frames a second |
| 8x | frame p95 17.6 to 17.7 ms, 67 to 75 ticks a second shown | 2.8 ticks a second shown | 6.8 ticks a second shown |

With vsync off the window draws 68 to 78 frames a second at either speed (130 to
195 before filters). Each stage's p95 against the limit that says to speed it
up:

- the tick's World, built in the replay worker: 4.0 to 4.7 ms (limit 5)
- the draw list, rebuilt every frame while an `animate()` runs on screen:
  3.6 to 4.2 ms (limit 4, crossed in one run); `incremental.mjs` is the fix if
  it keeps crossing. Filters do not change this stage
- compose 1.5 to 2.0 ms, the GPU 2.9 to 3.7 ms (0.3 before filters)

The frame is about 6 ms longer at p95 than before filters, and the stages above
add up to less than that: the rest is encoding the frame's many small passes
(14 surfaces and about 350 runs on this view), which was not measured apart.

A seek's World takes 0.8 to 1.3 s because it replays the map forward from the
nearest snapshot; building it is under 5 ms of that. Process memory after the
two passes over 20 ticks and every level grew by 1.2% fresh (2,767 to 2,799
MiB) and 1.8% cached (2,847 to 2,899 MiB), with one atlas layer in use. The
cache takes 138 MB on disk.
