# Replay file, v4 to v9

The file `crates/replay-recorder` writes: what the map looked like every tick.
`crates/replay-format` is the one implementation of it, used by the recorder to
write and by `replay-dump`, the viewer's `replay-view` and the tests to read.

This file is the contract. Change it and `crates/replay-format` together.

The recorder runs on a live server, so its recordings have to outlive layout
changes. A layout change bumps the version, and the reader keeps reading every
older version a deployed recorder wrote. The recorder writes v9, and `replay-dump
repack` writes any version as v9, with `--share-icons` moving its compiled icons
into an icon pack. The reader takes v1 to v9 and refuses anything else. The
versions differ only here:

- **v1** (the recorder at `e5e8450f`, the first one deployed): a Chat record
	ends at its html, with no pictures.
- **v2**: a Chat record ends with its picture list (§ "Chat").
- **v3**: an ImagesEdit record (tag 25). A v1 or v2 file never holds one.
- **v4**: the header ends with the world's `map_format` and `icon_size`, and an
	Atom record holds its bounds. A v1 to v3 file has neither, so a reader
	treats the world as `TOPDOWN_MAP` with the icon size it was told, and an atom
	as one tile.
- **v5**: a v4 file whose compiled `.dmi` files were moved into an icon pack.
	The header ends with the pack's name, and a StoredResource record (tag 26)
	stands in for each moved Resource
	([StoredResource and the icon pack](#storedresource-and-the-icon-pack)). Every
	other byte is the v4 file's.
- **v6**: an Atom record ends with its `next` link, and a Particles record
	(tag 27) exists. The header always ends with the icon pack's name, empty
	until the recorder is given a pack. `repack --share-icons` writes the file
	again as v8.
- **v7**: a MobName record (tag 28) exists. A v1 to v6 file never holds one.
- **v8**: TurfArea (tag 29) and AreaAppearance (tag 30) records exist. A v1 to
	v7 file never holds one, and a reader draws no areas for it. One zstd frame
	spans many pieces (§ "Pieces and frames"), and records are written as
	§ "v8 records" says, many of them against what came earlier in their frame.
	An Atom no longer holds BYOND's change counter. A v8 file written before
	2026-12-06 (TurfArea and AreaAppearance only, never deployed) does not read.
- **v9**: a Sound record (tag 0) exists, and the icon pack can hold compiled
	sound files (type 2) as well as `.dmi` files. A v1 to v8 file never holds
	either. Every other byte is laid out as in v8.

Recordings made with this tree between `c5d57fae` and the bump to v2 say v1
but carry a picture list, so they do not read. Only local test recordings were
made with those builds.

Every integer and float is little-endian at its stated width. Nothing is
padded. An id of `0xFFFF` means "none", BYOND's own convention for strings,
appearances and resources.

## Layout

```text
header
piece*
```

A crash can leave a partly written piece at the end. A reader stops at the
first piece it cannot read in full or cannot decompress, and keeps everything
before it. The same goes for a file still being written: the recorder appends
whole pieces, so a reader that follows it reads a piece only once all of it has
arrived, and the End record says the file is complete. The browser viewer does
this ([Hosting recordings](../tools/replay-viewer/README.md#hosting-recordings)).

## Header

| Field | Type | Meaning |
|---|---|---|
| magic | `[u8; 8]` | `byondrpl` |
| version | `u32` | `8` (a reader also takes `1` to `7`) |
| header_len | `u32` | Bytes from the start of the file to the first piece, magic included. A reader skips any fields past the ones it knows |
| byond_version | `u32` | e.g. `516` |
| byond_build | `u32` | e.g. `1687` |
| platform | `u8` | `0` Windows, `1` Linux |
| start_unix_ns | `u64` | Wall clock when recording started |
| recorder_version_len | `u16` | |
| recorder_version | bytes | UTF-8, the `replay-recorder` crate version |
| recorder_commit_len | `u16` | |
| recorder_commit | bytes | The git commit the recorder was built from, 12 hex digits, with `+dirty` when its code had uncommitted changes; `unknown` without git |
| recorder_build_id_len | `u16` | |
| recorder_build_id | bytes | The build stamp. `build_production.ps1` files the shipped binary's symbols under `crates/replay-recorder/dist/symbols/<build id>/` |
| compiled_resources | `u32` | How many resources the world was compiled with, read from BYOND's resource cache at the start. A resource id at or past it was made at run time. A reader does not need it: every resource a record names has its own Resource or StoredResource record. `repack --share-icons` moves the type 3 resources under it into the icon pack |
| codebase_len | `u16` | |
| codebase | bytes | UTF-8, the game the world is, as DM passed it to `replay_recorder_start` (`"tgstation"`, `"monkestation"`); empty when it did not say. The replay viewer draws a tick nobody was online for through that game's plane masters |
| map_format_present | `u8` | v4 and later. `1` when a `map_format` follows, `0` when the DM shim did not pass one |
| map_format | `u16` | Only when present. `world.map_format`: `0` `TOPDOWN_MAP`, `1` `ISOMETRIC_MAP`, `2` `SIDE_MAP`, `0x8000` `TILED_ICON_MAP`. The viewer sorts by it |
| icon_size_present | `u8` | v4 and later. `1` when an `icon_size` follows, `0` when the shim did not pass one |
| icon_width, icon_height | `u16` each | Only when present. `world.icon_size` in pixels |
| icon_pack_len | `u16` | v5 and later |
| icon_pack | bytes | v5 and later. UTF-8, the file name of the icon pack, in the recording's own folder; empty in a v6 or later file whose icons are still inside |

## Pieces and frames

| Field | Type | Meaning |
|---|---|---|
| compressed_len | `u32` | |
| raw_len | `u32` | The top bit set: this piece continues the zstd frame of the piece before it (v8 only) |
| bytes | `compressed_len` bytes | zstd |

A piece decompresses to exactly `raw_len` (top bit cleared) bytes of records,
and holds whole ticks only.

Up to v7 a piece (a "chunk" then) is one whole zstd frame with its content
checksum and content size set, the same framing as
[`.utracy` v3's chunks](https://github.com/auxtools/rtracy3/blob/main/docs/utracy_v3.md#chunks)
without its totals table, so a reader can start at any piece.

In v8 one zstd frame runs across many pieces, so zstd can match what it saw
minutes earlier. The writer flushes the frame at the end of each piece, so each
piece decodes as soon as it is written. It ends the frame (with its content
checksum; its content size only when the frame is a single piece) at the end of
the first piece that brings the frame to 16 MiB of records. The End record
always goes out in a frame-ending piece. A reader decodes a frame's pieces in order through one
zstd stream, and can start reading only at a piece whose top bit is clear,
where its record context (§ "v8 records") starts empty too. The last frame of a
file may never end, after a crash or when nothing was waiting at the finish:
every piece of it still reads, only its checksum is missing.

The live writer compresses at level 8 with a 2^22-byte window (about 17 MiB for
the whole writer), and starts a frame at level 3 instead while more than a
quarter of its memory budget waits to be written. It ends a piece once about
1 MiB of records waits, and at least once a second: round 19787's records cut
that way averaged 98 KB of v8 records a piece.

`replay-dump repack` reads a finished file of any version and writes it again
as v8, one piece per 16 MiB frame, at level 12
([Making a finished recording smaller](../crates/replay-recorder/README.md#making-a-finished-recording-smaller)).
With `--share-icons` it also moves the compiled icons into the pack.

## Records

Each record is a `u8` tag, then its fields. That is how a v1 to v7 piece holds
them, and how the recorder's game thread hands them to its writer thread. A v8
piece holds the same records written as § "v8 records" says.

| Tag | Record | Fields |
|---|---|---|
| 0 | Sound | v9. `u32 mob_slot`, `u32 len`, the message bytes: a sound BYOND sent the client on that mob ([Sound](#sound)) |
| 1 | Tick | `u32 seq`, `u64 unix_ns`, `f32 world_time`. Starts a tick. `seq` counts from 1. `world_time` is `world.time` in deciseconds, read in `send_maps`, so the same value DM saw during the tick. An Atom's `appearance_time` is on this clock, so a reader turns it into wall time through the ticks' `world_time` and `unix_ns` |
| 2 | MapSize | `u16 maxx, maxy, maxz`. Written in the first tick and whenever the size changes. Every cell gets a Turf record in the same tick, and from v8 a TurfArea record |
| 3 | String | `u32 id`, `u32 len`, bytes. Not assumed to be UTF-8 |
| 4 | Appearance | `u32 id`, then the body below |
| 5 | Release | `u8 kind` (0 appearance, 1 string), `u32 id`. The id is free; a later definition of it is something new |
| 6 | Atom | see below |
| 7 | AtomGone | `u8 kind` (2 obj, 3 mob), `u32 slot` |
| 8 | Turf | `u32 cell`, `u32 appearance` |
| 9 | Marker | `u16 len`, bytes. Text DM passed to `replay_recorder_mark` |
| 10 | TickEnd | `u32 cost_ns`: what the recorder itself spent on this tick |
| 11 | End | `u8 reason` (0 stopped, 1 writer fell behind, 2 recorder error), `u32` releases that arrived on a thread other than the game thread. Last record of the file, outside any tick |
| 12 | Chat | see below |
| 13 | Client | `u8 event` (0 login, 1 logout, 2 now controls a mob), `u16 len` ckey bytes, `u32 mob_slot`: a mob table slot, the same number Atom records use, or `0xFFFFFFFF` for login and logout |
| 14 | Flick | see below |
| 15 | VisContents | see below |
| 16 | View | see below |
| 17 | Screen | `u32 mob`, `u32 count`, `count` x ref: the whole `client.screen` of the client on that mob, in list order. Empty means cleared |
| 18 | Images | `u32 mob`, `u32 count`, `count` x `u32` image id: the whole `client.images`, in list order |
| 19 | Image | see below |
| 20 | ImageGone | `u32 id`. No client list and no `vis_contents` list names the image any more, or it was deleted |
| 21 | ViewGone | `u32 mob`. The mob's client left it: a reader forgets its View, Screen and Images |
| 22 | Resource | `u32 id`, `u8 type`, `u32 len`, bytes: a resource, as BYOND stores it ([Resource](#resource)) |
| 23 | Animation | see below |
| 24 | Alias | see [Hidden ckeys](#hidden-ckeys) |
| 25 | ImagesEdit | see [ImagesEdit](#imagesedit) |
| 26 | StoredResource | A file with an icon pack only. `u32 id`, `u8 type`, `[u8; 32]` SHA-256, `u64 offset`, `u32 len`: a Resource whose bytes are in the icon pack ([StoredResource and the icon pack](#storedresource-and-the-icon-pack)) |
| 27 | Particles | v6. See [Particles](#particles) |
| 28 | MobName | v7. `u32 mob_slot`, `u16 len`, name bytes (not assumed to be UTF-8): the name game code gave the mob in that slot with `replay_recorder_mob_name`, for a viewer to show instead of the name its appearance carries. Empty means it has none any more. Names the mob that holds the slot at that point in the tick, so it comes after the tick's AtomGone and Atom records. AtomGone of the mob forgets the name |
| 29 | TurfArea | v8. `u32 cell`, `u32 area`: the area the cell is in now, an id in BYOND's area table, `0xFFFF` for none. Written after the cell's Turf record when both changed |
| 30 | AreaAppearance | v8. `u32 area`, `u32 appearance`: what the area looks like now, drawn on every cell in it before the turf. `0xFFFF` when the area is gone; its id can come back as a new area. Written in the first tick for every area, then whenever one changes |

A **ref** below is `u8 tag`, `u32 id`, using BYOND's Value tags: `0` null, `1`
a turf, whose id is its map cell; `2` an obj and `3` a mob, whose id is their
slot, the same numbers Atom records use; `4` an area, by its id; `0x0D` an
image, by its id.

### What each player sees

The recorder reads every connected client each tick, and files what it found
under the slot of the mob that client controls. That needs no DM call, so a
player shows up even in a game that never calls `replay_recorder_client`. A
client that moves to another mob gets ViewGone on the old mob and View,
Screen and Images on the new one. A mob's AtomGone forgets them too.

**View**, written whenever any field changes:

| Field | Type | Meaning |
|---|---|---|
| mob | `u32` | The mob's slot |
| ckey_len, ckey | `u16`, bytes | The mob's ckey |
| eye | ref | `client.eye` |
| virtual_eye | ref | Where the view is centered: the eye, or the turf or atom BYOND holds it on (`lazy_eye`, `edge_limit`) |
| view | `u16 x2` | The view's width and height in tiles, as BYOND caches them after clamping |
| pixel | `i16 x4` | `client.pixel_x`, `pixel_y`, `pixel_w`, `pixel_z`. They move the map, not the HUD |
| perspective | `u8` | `0` `MOB_PERSPECTIVE`, `1` `EYE_PERSPECTIVE` |
| sight | `u16` | The mob's `sight` |
| see_invisible, see_in_dark | `u8` each | The mob's |
| see_infrared | `u8` | `1` or `0` |

**Image**, an `/image` some client lists or some `vis_contents` list names, written when it
first is named and whenever its appearance, `loc` or `vis_contents` changes:

| Field | Type | Meaning |
|---|---|---|
| id | `u32` | Its slot in BYOND's image table, the number Images records use |
| appearance | `u32` | What it shows, pixel offsets included |
| loc | ref | What it is attached to: a turf, an obj, a mob, an area, or null |
| count | `u16` | |
| vis | `count` x ref | Its `vis_contents` |

Images nobody lists are not recorded.

### ImagesEdit

A change to a client's `client.images`, written in place of Images when it is
shorter. The recorder writes it only after checking that it rebuilds the new
list exactly, so a reordered list, or one with the same image twice, is
written whole.

| Field | Type | Meaning |
|---|---|---|
| mob | `u32` | The mob's slot |
| removed_count, removed | `u32`, `count` x `u32` | Image ids that left the list |
| inserted_count, inserted | `u32`, `count` x (`u32 position`, `u32 id`) | Images that joined |

A reader takes the mob's list, drops every id in `removed` (each must have been
there), then puts each inserted id at its `position` in the finished list,
lowest position first. A position past the end of the list, or a removed id
the list does not hold, breaks the file. `replay_format::apply_images_edit` is
that rule in code, shared by the recorder and the reader.

### Flick

One `flick()` the server sent to every client, in the tick whose map send
carried it.

| Field | Type | Meaning |
|---|---|---|
| target | ref | An obj, a mob, a turf, or an image (tag `0x0D`) the file holds. Flicks on areas are not recorded |
| icon_state_len, icon_state | `u16`, bytes | The state the flick plays. Empty when `flick()` was given only an icon |
| icon | `u32` | The resource the state plays from, or `0xFFFF`. A flick given only a state carries the target's own icon here |

The state plays once from the tick's time, then the target shows its own
appearance again. An `/icon` datum passed to `flick()` arrives as a resource
the game made at run time, with its Resource record before the Flick.

### Sound

A sound BYOND sent one client, in the tick it was sent in, after the tick's
AtomGone and Atom records. `client << sound(...)` sends at once rather than
with the map, so each client that heard a sound has its own record, holding
the bytes of BYOND's type-109 message to it. The position, volume and
everything else in it are the ones the game worked out for that listener: the
recorder does not read them, only copies them. A client with sound turned off
is sent nothing, so it gets no record. AtomGone of the mob before the Sound
in the same tick drops it.

The message starts with the sound file's resource id as a `u32`, `0xFFFF` for
none, with its Resource or StoredResource record before the Sound. Then `u8
repeat`, `u8 wait`, `u8 channel`, `u16`, and a `u8` flags byte saying which of
the rest follow, as BYOND's own client reads them (its `client_sound_parse`).
`crates/replay-recorder/src/sound.rs` has the recorder's side.

### Animation

A target's whole `animate()` chain, oldest step first, written whenever it
differs from the last one the file has for that target. Empty means the target
has none any more.

| Field | Type | Meaning |
|---|---|---|
| target | ref | An obj, a mob, a turf, or an image (tag `0x0D`) the file holds. Areas and clients are not recorded |
| count | `u16` | |
| steps | `count` x step | |

Each step is one node of BYOND's animation chain, field for field:

| Field | Type | Meaning |
|---|---|---|
| from, to | `u32` each | Appearance ids before and after the step, `0xFFFF` on a slice node |
| time | `f32` | Deciseconds |
| loop | `i32` | On a sequence's first step: the DM `loop`, -1 for forever |
| start | `f32` | World time the step starts |
| slice_delay | `f32` | `ANIMATION_SLICE`'s start, on its node only |
| flags | `u32` | As BYOND stores them, its own bookkeeping bits included, except `0x8000_0000`, which the recorder clears |
| sequence_id | `u16` | Set on a sequence's first step. The recorder writes 0 on the others, and an older recording holds leftover memory there |
| easing | `u8` | |

A client was sent the chain on the tick it changed and timed it from then, so
a reader times it from the Tick it came in: a step's delay is its `start`
minus that Tick's `world_time`, counted from that Tick's `unix_ns`.

### Particles

An obj's or mob's `particles` (only objs and mobs carry them), written when
the set differs from the last one the file gave that atom: a new set, a var of
the set changed, or none any more.

| Field | Type | Meaning |
|---|---|---|
| owner | ref | The obj or mob |
| set | `u32` | The `/particles` datum's id, `0xFFFF` for none any more |
| len, bytes | `u32`, bytes | The set's settings exactly as BYOND sends them to a client, after the datum id; empty with `0xFFFF`. `replay_format::particle_parts` splits them up |

The recorder gets the bytes from BYOND's own particle-set writer, so they are
what a client got that tick. Particles themselves are never in the file: each
client rolls its own, so no replay can match what a player saw, only something
that looks alike. A set the same atom keeps through a settings change keeps its
particles; the reader keeps the time the atom first got that datum for that.
An icon the set names (its `icon` var) gets a Resource record before it.

### Resource

A resource file, written the first time an Appearance (its `icon`, a filter's,
or one in its maptext), a Flick, a Sound or another Resource names it; fonts are the
exception below. This covers the files compiled into the world and the ones
the game made at run time. Its bytes are copied as BYOND
stores them, from `<world>.rsc` or `<world>.dyn.rsc`:

- **type 2**: a sound file, `.ogg`, `.wav` or `.mp3`, as the world was built
  with it. A Sound names it.
- **type 3**: a whole `.dmi`. A compiled one is the file as the world was built
  with it. A run-time one comes from `fcopy_rsc()` of a file, or an icon a
  library such as rust-g wrote. A PNG with no DMI text in it is one unnamed
  state.
- **type 12**: an `/icon` the game built (`icon()`, `Blend`, `Insert`, ...),
  stored as `DDMI`, a `u32` length, then a list of operations that rebuilds
  the icon from the icon resources it names.
  `crates/replay-format/src/ddmi.rs` reads the list, and
  `crates/replay-view/src/ddmi.rs` runs it, ported from seeker-mcp's
  `core/render/ddmi.mjs`.
- **type 14**: a font file. The recorder writes every compiled one in the
  first tick, whether or not anything names it: maptext draws with them by
  family name, so no Appearance points at one. Same type on Windows and Linux.
- Anything else arrives with its own type, and the viewer draws none of it.

A maptext string can name icons too: `\icon[x]` reaches the string as
`<IMG CLASS=icon SRC=[0xc000NNN]>`, a resource by id in the low 24 bits, and
`ICONSTATE='state'` when the thing has one. Each one gets a Resource record
before the Appearance that holds the string. `replay_format::maptext_icons`
reads those ids.

An op list only names resources that already have a Resource or
StoredResource record before it, compiled ones included. BYOND writes a nested
`/icon` into the list itself rather than by id, so an op list names another
made-at-run-time resource only when its source already was one, like
`icon(A.icon)`.

### StoredResource and the icon pack

A v5 file is a v4 file whose compiled `.dmi` files (type 3, id under the
header's `compiled_resources`) were moved into an icon pack, one file other
recordings share, since every round on one game build carries the same ones.
Each moved Resource record becomes a StoredResource with the same id and type,
in the same place, and defines the id the same way. Fonts and resources made at
run time stay inside the recording.

The pack is a file in the recording's own folder, named in the header:

| Field | Type | Meaning |
|---|---|---|
| magic | `[u8; 8]` | `byondicn` |
| version | `u32` | `1` |
| entries | | Until the end of the file: `[u8; 32]` SHA-256 of the bytes, `u32 len`, then the bytes as BYOND stored them, not compressed (a `.dmi` is a PNG already) |

A recorder given an `icon_pack` writes StoredResource records itself
([Recording into the icon pack](../crates/replay-recorder/README.md#recording-into-the-icon-pack)). Such a file names the pack from
its first byte, and holds both kinds: a compiled `.dmi` the pack did not hold yet stays a Resource
record, so a reader takes each record as it comes. From v9 a recorder puts compiled sound files
(type 2) in the pack the same way; `repack --share-icons` still moves only `.dmi` files.

Entries are only ever appended, and the same bytes go in once. A writer appends only while it holds
the pack's lock and syncs before any recording points at the new bytes. A pack that ends in half
an entry is cut back to its last whole entry once every whole entry before it hashes right, and
the cut-off bytes are kept beside it. A
StoredResource holds the offset of its bytes in the pack, so a reader seeks
straight to them and checks the hash. Rewriting or trimming a pack breaks every
recording that points past the change. `crates/replay-format/src/pack.rs`
reads and writes it.

### VisContents

A holder's whole `vis_contents`, in list order, written whenever it differs
from the last one the file gave for that holder.

| Field | Type | Meaning |
|---|---|---|
| holder | ref | An obj, a mob or a turf |
| count | `u16` | |
| members | `count` x ref | An empty list means the holder's list was cleared |

A member with no `loc` is still drawn, wherever a holder shows it.

### Chat

One `to_chat` message, or one message DM put in the everyone feed itself.

| Field | Type | Meaning |
|---|---|---|
| global | `u8` | `1`: the message belongs in the feed everyone can read |
| recipient_count | `u16` | |
| recipients | `recipient_count` x (`u16` len, bytes) | The ckeys it reached |
| type_len, type | `u16`, bytes | tgchat's message type, often empty |
| text_len, text | `u32`, bytes | The plain-text form, often empty |
| html_len, html | `u32`, bytes | What the chat panel shows |
| image_count | `u16` | v2 on; a v1 Chat ends at the html and has no pictures |
| images | `image_count` x image | The `<img>`s in html that have a picture, below |

Each image:

| Field | Type | Meaning |
|---|---|---|
| src_len, src | `u16`, bytes | The img's `src` exactly as html has it, which is how a viewer finds the img |
| kind | `u8` | `0` an icon, `1` an appearance |
| (kind 0) resource | `u32` | The icon's resource |
| (kind 0) state_len, state | `u16`, bytes | The icon state asked for, url-decoded; empty for none |
| (kind 0) dir | `u8` | The dir asked for; 0 for none |
| (kind 0) frame | `u16` | The frame asked for, from 1; 0 for none, which shows the first |
| (kind 1) appearance | `u32` | The obj or mob's appearance when the message went out |

A browser control takes `<img src='\ref[thing]'>`, and by the time the
recorder sees the html, `\ref` has become `[0xTTNNNNNN]`: the Value tag on
top, the id under it. The recorder gives a picture to three kinds of src:

- **An icon file** (`\ref['x.dmi']`, tag `0x0C`) with its query string
  (`?state=..&dir=..&frame=..`), or `\icon`'s `ICONSTATE`, `ICONDIR` and
  `ICONFRAME` attributes. Kind 0.
- **An obj or mob** (tags `0x02`, `0x03`). Kind 1, read when the message went
  out: tgstation's `ma2html` shows a screen object it deletes seconds later,
  and an obj's slot gets reused, so the map at playback time cannot say what
  it showed.
- **A browser asset URL** (`icon2html`'s `asset.<hash>.png`) the game named
  with `replay_recorder_asset`. Kind 0 with no state, dir or frame: the asset
  is already one frame.

Any other img (a turf, an `/image`, an asset nobody named, an outside URL) has
no entry. The Appearance or Resource an image names comes before its Chat
record, in the same tick.

How a viewer builds the two kinds of feed:

- **One player's chat log:** every Chat record whose recipients include that
	ckey. The Client records say which mob the ckey controlled at the time.
- **The everyone feed:** every Chat record with `global = 1`.

A `to_chat(world)` message is one record with `global = 1` and every
recipient listed. A message the game sends player by player (OOC, station
announcements) is one normal record per call, plus one extra record with
`global = 1` and no recipients, so it shows once in each feed.

Messages the game marks `confidential` (admin and mentor channels, tickets,
PMs) are never recorded.

### Hidden ckeys

A recording started with a key (`replay_recorder_start`'s `ckey_key`) never
writes a ckey. Every ckey field in a Client, a View and a Chat's recipients
holds an alias instead: `anon1`, `anon2`, ..., numbered in the order the ckeys
first appear, per file. A ckey that is empty stays empty. Nothing else in the
file is changed: chat text and html, markers and mob names can still say a
ckey.

The first time an alias is used, an Alias record comes right before the record
that uses it.

| Field | Type | Meaning |
|---|---|---|
| alias_len, alias | `u16`, bytes | |
| sealed_len, sealed | `u16`, bytes | The ckey, sealed with the key: 24 bytes of nonce, then the ciphertext and its 16-byte tag |

The sealing is XChaCha20-Poly1305. Its key is the SHA-256 of the key's UTF-8
bytes. The alias is the associated data, so a sealed ckey does not open under
another alias. The opening code is `replay_format::ckey_seal`. A wrong key fails
the tag check, which is how a viewer tells it apart from the right one.

Aliases start over in every file, so a ckey cannot be followed from one
recording to the next without the key. A short key can be guessed offline by
anyone holding the file, so the key should be long and random.

### Atom

| Field | Type | Meaning |
|---|---|---|
| kind | `u8` | `2` obj, `3` mob: BYOND's own Value tags |
| slot | `u32` | The atom's id in its table. `\ref` shows it as the low 24 bits |
| loc_tag | `u8` | The loc's Value tag: `0` null, `1` turf, `2` obj, `3` mob |
| loc_data | `u32` | For a turf, its map cell; otherwise the container's slot |
| appearance | `u32` | The appearance the atom shows, **without** its pixel offsets |
| dir | `u8` | |
| pixel | `i16 x4` | `pixel_x`, `pixel_y`, `pixel_w`, `pixel_z`. Add these to the appearance's own |
| step | `f32 x2` | `step_x`, `step_y` |
| bounds | `i16 x4` | v4 and later. `bound_x`, `bound_y`, `bound_width`, `bound_height`: the box `SIDE_MAP` sorts by. It is read when the atom is read, and a bound changing alone does not make the recorder read the atom again |
| appearance_time | `f32` | World time of the last `icon` or `icon_state` change, which restarts the icon's animation |
| counter | `u16` | v1 to v7 only. BYOND's change counter for the atom, which nothing reads; a reader skips it |
| next | `u32` | v6 and later. The slot after it in its container's list of objs (or of mobs), `0xFFFF` for the last. See below |

**The order on a tile.** BYOND keeps each turf's objs, and its mobs, in a list
oldest first (a newcomer goes at the end), and draws things that tie on plane
and layer in that order. `next` is
read when the atom is, so it is fresh only in that tick: a neighbor's link
changes when something after it leaves or arrives, without that neighbor being
read again. A reader keeps each tile's list in arrival order and, at each
TickEnd, follows the links read in that tick back from the one marked last,
and moves that run to the end. Everything that came onto the tile in the tick
is in that run, or the file breaks a rule. `state::State` does this; a v5 or
older file has no links and keeps arrival order.

The pixel offsets live on the atom. `pixel_x = 5` leaves the appearance alone
and writes the atom, and `appearance = X` with offsets in `X` stores a copy of
`X` without them and writes the offsets to the atom.

### Turf cells

A cell is `(x - 1) + maxx * (y - 1) + maxx * maxy * (z - 1)`. A Turf record
with appearance `0xFFFF` is a cell with no turf.

### Appearance body

Fields in this order. String fields are string ids.

| Field | Type |
|---|---|
| name, icon_state, maptext, screen_loc, render_source, render_target | `u32` each |
| icon | `u32` resource id |
| flags | `u64`, BYOND's own appearance bitfield: opacity, density, mouse_opacity, appearance_flags and the rest |
| dir | `u8` |
| invisibility | `i8` |
| pixel_x, pixel_y, pixel_w, pixel_z, icon_w, icon_z | `i16` each |
| glide_size, layer | `f32` each |
| maptext_x, maptext_y | `i16` each |
| maptext_width, maptext_height | `u16` each |
| color | `u32`, RGBA bytes in order |
| blend_mode | `u8` |
| plane | `i16` |
| vis_flags | `u16` |
| transform | `u8` present, then `f32 x6` (`a` to `f`) when present |
| color_matrix | `u8` present, then `f32 x20` when present |
| overlays | `u16` count, then that many `u32` appearance ids. `0xFFFF` is an empty entry that draws nothing: DM's `overlays += null` keeps one |
| underlays | the same |
| filters | `u8` count, then that many filters |

Each filter, the same layout for every filter type:

| Field | Type |
|---|---|
| kind | `u8`: 1 blur, 2 outline, 3 drop_shadow, 4 motion_blur, 5 wave, 6 ripple, 7 alpha, 8 displace, 9 color, 10 radial_blur, 11 angular_blur, 12 rays, 13 layer, 14 bloom |
| flags | `u16`: `flags`, or `space` on a color filter |
| fields | `u32`: which fields the filter set, as BYOND marks them |
| values | `f32 x7`: the filter's numbers, in the order its record keeps them (below) |
| color | `u32`, RGBA bytes in order |
| icon | `u32` resource id. A filter with no icon holds `0`, which is also the first resource's id: it only means an icon on alpha, displace and layer filters with no `render_source` |
| render_source | `u16` length, then bytes |
| name | `u32` string id, `0xFFFF` for an unnamed filter |
| color_matrix | `u8` present, then `f32 x20`. A `color` given as a matrix, and the `color` of a layer or rays filter, which BYOND turns into one |
| transform | `u8` present, then `f32 x6` |
| blend_mode | `u8` |

Where each filter type keeps its numbers in `values`, the same on 516.1687
Windows and Linux. The probe world sets one filter of each type with distinct
values and checks every slot (`crates/replay-format/tests/probe_world.rs`, case
`filters`). A rays or color filter given no color stores no matrix, or an
identity one (case `filter_defaults`), and a reader draws a missing matrix as no
change.

| Type | values[0..7] |
|---|---|
| blur | size |
| outline | size; `color` is the outline color |
| drop_shadow | size, offset, x, y; `color` is the shadow color |
| motion_blur | -, -, x, y |
| wave | size, offset, x, y |
| ripple | size, radius, x, y, repeat, falloff |
| alpha | -, -, x, y; `render_source` or `icon` is the mask |
| displace | size, -, x, y; `render_source` or `icon` is the map |
| color | none; the matrix is in `color_matrix` |
| radial_blur, angular_blur | size, -, x, y |
| rays | size, offset, x, y, density, threshold, factor |
| layer | -, -, x, y; `color_matrix`, `blend_mode`, `render_source` or `icon` |
| bloom | size, offset; `color` is `threshold` with `alpha` in its alpha byte |

Left out on purpose: `desc`, `suffix` and `text` (never drawn), the three
mouse pointers, the luminosities, `verbs`, BYOND's `unknown_68`, and the cached
bounding boxes, which a viewer can work out.

## v8 records

`replay_format::codec` is the implementation. In this section `var` is an
unsigned LEB128 varint (seven bits a byte, low first), `zig` a zigzag varint
(`0, -1, 1, -2` as `0, 1, 2, 3`), and `opt` an id that may be `0xFFFF`: a `var`
of `0` for `0xFFFF`, the id plus one otherwise. A ref is `u8 tag, var id`, and
a list of refs a `var` count, then the refs.

### A piece

| Field | Type | Meaning |
|---|---|---|
| count | `var` | Records in the piece as written, a run of Releases counting once |
| tags | `count` bytes | Each record's tag, in order |
| present | `var` | Bit `n` set: tag `n` has bodies here. Tags run 0 to 31, so every bit is in use from v9 |
| lengths | `var` per set bit, lowest first | Bytes of that tag's bodies |
| bodies | | Each present tag's bodies, lowest tag first |

A reader walks the tags and takes each record's body from its tag's run,
which zstd compresses better than records side by side. Every run has to end
exactly where its last record does.

**What a frame remembers.** A reader keeps, from the start of the frame: the
last Atom read for each kind and slot (forgotten at its AtomGone), the last
Appearance read for each `(icon, icon_state)`, the last Turf's cell, and the
last Tick's `world_time` (0 before one). The writer keeps the same and writes
against it, so a frame's first records stand on nothing earlier.

### Bodies

Records not listed keep the v7 body exactly.

| Tag | Record | Body |
|---|---|---|
| 1 | Tick | `var seq`, `u64 unix_ns`, `f32 world_time` |
| 3 | String | `var id`, `var len`, bytes |
| 4 | Appearance | `var id`, then the fields that differ from fixed defaults (below) |
| 31 | Appearance, against the frame's last one with the same `icon` and `icon_state` | `var id`, `opt icon`, `opt icon_state`, then the fields that differ from that one |
| 5 | Release | A whole run of Release records: for appearances, then strings, a `var` count and the ids sorted, each as a `var` gap from the one before (the first from 0). A reader gives them back as single Release records in that order |
| 6 | Atom | `u8 kind`, `var slot`, `var mask`, then the fields the mask names, against the slot's last Atom in the frame or, with none, the default below |
| 7 | AtomGone | `u8 kind`, `var slot` |
| 8 | Turf | `zig` the cell minus the last Turf's cell minus 1, `opt appearance` |
| 29 | TurfArea | `var cell`, `opt area` |
| 30 | AreaAppearance | `var area`, `opt appearance` |
| 23 | Animation | target ref, `var` step count, the steps (below) |
| 15 | VisContents | holder ref, the member refs |
| 17 | Screen | `var mob`, the member refs |
| 18 | Images | `var mob`, `var` count, `var` image ids |
| 25 | ImagesEdit | `var mob`, `var` count, `var` removed ids, `var` count, `var position, var id` pairs |
| 19 | Image | `var id`, `opt appearance`, loc ref, the vis refs |
| 20 | ImageGone | `var id` |
| 10 | TickEnd | `var cost_ns` |

**Atom mask.** Bit 0 loc (`u8 loc_tag, var loc_data`), 1 appearance (`opt`), 2
dir (`u8`), 3 pixel (`zig` x4), 4 step (`f32` x2), 5 bounds (`zig` x4), 6
bounds absent (no bytes; a repacked v1 to v3 file), 7 appearance_time (`f32`),
8 appearance_time is the frame's last `world_time` (no bytes), 9 next (`opt`),
10 next absent (no bytes; a repacked v1 to v5 file). Floats compare bit for
bit, so `-0.0` and NaN payloads survive. The default Atom: loc 0 0, appearance
`0xFFFF`, dir 2, pixel and step 0, bounds `0, 0, 32, 32`, appearance_time 0,
next `0xFFFF`.

**Appearance mask.** A `var` with a bit per field that differs, then those
fields, in this order: 0 to 6 `name`, `icon_state`, `maptext`, `screen_loc`,
`render_source`, `render_target`, `icon` (`opt` each); 7 flags (`var`); 8 dir
(`u8`); 9 invisibility (`i8`); 10 pixel (`zig` x4); 11 `icon_w`, `icon_z`
(`zig` x2); 12 `glide_size` (`f32`); 13 layer (`f32`); 14 `maptext_x`,
`maptext_y` (`zig` x2); 15 `maptext_width`, `maptext_height` (`var` x2); 16
color (`u32`); 17 `blend_mode` (`u8`); 18 plane (`zig`); 19 `vis_flags`
(`var`); 20 transform (the v7 presence byte and floats); 21 color matrix
(below); 22 overlays, 23 underlays (`var` count, `opt` ids); 24 filters (the v7
filter list). The defaults are each field's most common value on Monkestation
round 19792: no strings and no icon, flags `0x29D0FC04`, dir 2, glide_size 8,
layer 3.75, maptext 32 by 32, color `0xFFFFFFFF`, plane -4, everything else 0
or empty.

**Color matrix.** `u8` kind: 0 none (nothing follows), 1 `f32` values, 2 `f16`
values. After 1 or 2, 3 bytes, a bit per value that is not the identity's, and
those values. The
writer uses `f16` when every value is finite and fits one, which rounds them:
the one lossy field in the format.

**Animation step.** A `u8` head (bit 0 `from` is the step before's `to`, or
`0xFFFF` on the first step; 1 `start` is relative; 2 `sequence_id` is not 0; 3
`loop_count` is not 1), `opt from` unless bit 0, `opt to`, `f32 time`, `zig
loop_count` if bit 3, `f32 start` (with bit 1, the time since the frame's last
`world_time`, used only when adding it back gives `start` to the bit), `var
flags`, `f32 slice_delay` only when `flags` has `0x8`, `u8 easing`. A reader
gets `sequence_id` back as 0 or 1 and `slice_delay` as 0 on a step without
`0x8`; nothing reads either otherwise. `codec::normalize` turns records into
what a v8 file gives back.

## Rules a tick follows

Order inside a tick: Tick, then the Marker, Client and Chat records in the
order the game sent them, each Chat after the Releases queued before it and
the definitions its pictures use, then the Releases not yet written, AtomGone
for the atoms BYOND freed, then Atom and AtomGone records, MapSize when the map
changed, Turf and TurfArea records, AreaAppearance, Particles, then the per-player records (ViewGone,
Image, View, Screen, Images or ImagesEdit, ImageGone), VisContents, Animation, Flick, MobName, then
TickEnd. VisContents comes after the Image records because a list can name an image. So a list or
a flick always comes after the records of the atoms it names, and an Images list or a VisContents
list after the Image records it names. Every String or
Appearance a record uses comes before that record, the first time the file
uses it after its latest definition or release. `0xFFFF` uses neither: it is
the "none" string, and an empty entry in an overlay or underlay list. A Resource comes before the
first Appearance, Flick, Chat or Resource that names it, once per file.

Markers, Client and Chat records queued after the last map tick are not lost
when the recording stops: the stop runs one last whole tick, which holds them
and rewrites anything the chat's releases freed, then End.

- **An id is defined once and then only referenced**, until a Release frees
	it. After a Release the same id can be defined again as something else.
- **A Release only names an id the file defined.**
- **BYOND only frees an appearance nothing shows.** So every atom, cell or
	area that showed an appearance when it was released gets a new record in the
	same tick.
- **A slot that now holds a different atom gets AtomGone, then Atom**, in the
	same tick, so a viewer never slides the old atom into the new one's place.
- **Overlays, underlays and filters are stored whole inside their
	appearance**, never by their own ids. BYOND never changes an appearance's
	lists in place, so an appearance id is enough to know its lists did not
	change.
- **An animation's steps show their appearances.** BYOND holds a reference
	on both appearances of every node, so a released appearance that a chain
	in the file still uses means that chain changed: it gets a new Animation in
	the same tick.
- **AtomGone, ImageGone and MapSize forget animations** the way they forget
	`vis_contents`: the obj, mob or image's chain, or every turf's. A turf
	chain still running comes again under its new cell number.
- **AtomGone also clears that atom's own `vis_contents`.**
- **A holder that listed an obj, a mob or an image when it went gets a new
	VisContents in the same tick.** BYOND takes a deleted atom out of every list that held it.
- **MapSize clears every `vis_contents` list**, since cell numbers change with
	the size, and every list that is not empty comes again in the same tick.
	An obj or mob keeps its tile across a MapSize without a new Atom record: a
	reader moves it to the tile's new cell number.
- **AtomGone forgets the atom's particles.**
- **A MobName only names a mob the file wrote**, and AtomGone of a mob forgets
	its name, so a mob that takes the slot next starts with none.
- **Something that came onto a tile is at the end of that tile's links** read
	in the same tick (§ "Atom").
- **A Flick, an Animation, a Particles or a VisContents only names atoms and
	images that exist and cells inside the map.** The same goes for a View's
	eyes, a Screen's members, and an Image's `loc` and `vis`.
- **A Screen, an Images list or an Image that named something that went away
	is sent again in the same tick**: a Screen or Image whose obj or mob got
	AtomGone, an Images list whose image got ImageGone, every Image after a
	MapSize, and an Image whose appearance was released. The same number may
	now mean something new, so the record comes again even when it reads the
	same.
- **An Images list only names images the file wrote**, and so does the list an
	ImagesEdit leaves.
- **A resource is defined before anything names it**: an
	Appearance's `icon`, a filter's `icon` on the alpha, displace and layer
	filters (the only ones that read it), a Flick's `icon`, or a Resource's op
	list. It is defined once and never released; ids are not reused within a
	server process.

`crates/replay-format/src/state.rs` checks all but the fifth (overlays) while
it reads, and `replay-dump stats` exits non-zero when a file breaks one.

## Resource ids

An `icon` is a resource id. The file holds the icon file behind every id it
names, in a Resource record ([Resource](#resource)), so a
reader needs neither the `.dmb` nor the `.rsc`. This section is how the world
itself maps an id to a file. For a file compiled into the world, the id is the
file's position in the world's file table, the last table in the `.dmb`: one
`(u32 uid, u8 type)` per resource, in id order. The uid then names the file's
entry in the `.rsc`.

The position in the `.rsc` is not the id. The two agree for the first few
hundred entries and then drift apart: on a Monkestation build (516.1687
Windows) the `.rsc` has 8,002 entries, 9 of them dead, and the file table
7,913. Of the icon ids a recording used, 35 of about 6,400 found their icon
state in the `.rsc` entry at the same position, and every uid in the file table
was a live `.rsc` entry of the same type.

The table starts with its entry count, two bytes wide in a small world (the demo
world) and four in tgstation. Nothing in the `.dmb` says where it starts, so
a reader finds it from the end of the file by taking the longest tail whose
count matches and whose uids are all in the `.rsc`.

A resource the game makes while it runs gets an id at or past the header's
`compiled_resources`, which equals the file table's length, and is in neither
file: its bytes are in `<world>.dyn.rsc`.

## Not in the file yet

Animations and flicks on areas and clients, images on areas, sound, and
`.add-particles` bursts.

Speech bubbles are in the file as far as a player saw them: a game that draws
them as `/image`s in `client.images` (tgstation's runechat) gets one Image per
hearer, with its Animation. Speech no player heard leaves nothing.
