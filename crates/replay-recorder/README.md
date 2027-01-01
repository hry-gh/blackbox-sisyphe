# replay-recorder

Records what a BYOND 516.1687 or 516.1694 world's map looks like every tick, into a file a
viewer can play back later. Windows and Linux.

**Status:** records objs, mobs, turfs and the appearances they show (filters
included), their `vis_contents`, every `flick()` on them, the chat log, which
mob each player controls, the names game code gave its mobs, what each player sees (their view, eye, sight vars,
`client.screen`, `client.images` and the images those and `vis_contents` lists name), `world.time`, and
the bytes of every icon file that something shows and every font file, so a
recording needs no world files. A browser viewer plays a recording back from the one file
([tools/replay-viewer](../../tools/replay-viewer/README.md)), until `repack --share-icons` moves its
compiled icons into a pack beside it (below).
The format: [docs/replay_format.md](../../docs/replay_format.md).

Three crates:

| Crate | What |
|---|---|
| `crates/replay-recorder` | The DLL (`replay_recorder.dll` / `libreplay_recorder.so`) and its DM interface |
| `crates/replay-format` | The file format: records, chunks, and `State`, which replays a file and checks it follows its own rules |
| `crates/replay-dump` | Prints a recording and checks it |
| `crates/replay-view` | Seeks a recording and answers what a rectangle of the map shows, for the browser viewer, which runs it as WebAssembly, and for the native viewer (`crates/replay-native`), which reads its map from Rust on the desktop and in its own WebAssembly build |

## Linux is first-class

Linux is not a port of the Windows recorder. It is the same product, and a
change counts as done only when it works on both:

- **Run both probes.** `run_probe.ps1` and `run_probe.sh` (see Testing) must
	both pass before a change is finished. A green Windows probe says nothing
	about Linux.
- **Check every BYOND fact on both binaries.** `libbyond.so` is its own build
	of BYOND, with its own field positions, function shapes and quirks; the
	slot-reuse cases below only fail on Linux. A fact read on `byondcore.dll`
	is unverified on Linux until someone reads it there.
- **Ship both.** `build_production.ps1` builds both platforms' libraries by
	default and gives them one build ID. Do not ship one platform's library on its own.
- **A Windows-only result is an open gap, not a footnote.** Record it as
	unverified on Linux until the Linux side is checked.

## Recording

`replay_recorder.dm` is the DM interface: `replay_recorder_start(path,
codebase, budget_mib, ckey_key, icon_pack)` (it adds the world's `map_format` and
`icon_size` to the header itself, so a game's call does not change),
`replay_recorder_stop()`, `replay_recorder_mark(text)`,
`replay_recorder_chat(ckeys, type, text, html, is_global)`,
`replay_recorder_asset(url, resource)`,
`replay_recorder_client(event, ckey, mob)`, `replay_recorder_mob_name(mob, name)`,
`replay_recorder_status()`. Each
proc comments its arguments and return value. The library name comes from
`REPLAY_RECORDER_DLL` in DreamDaemon's environment, or the
`REPLAY_RECORDER_DLL` define, and defaults to `replay_recorder.dll` /
`./libreplay_recorder.so`. The `./` makes Linux look in the world's folder.

- **Only 516.1687 and 516.1694.** `start` refuses any other build, because the struct
	offsets it reads were checked on those builds.
- **Stop it in `/world/Del()`, and before a hard reboot.** `Del` also runs on
	`world.Reboot()`. A reboot frees every appearance and string id without
	going through the functions the recorder hooks, so a recording that runs
	past one shows the wrong thing from then on. A server killed and restarted
	never reaches `Del`, so the game has to stop the recording first.
- **Chat and client events come from DM.** The recorder cannot see chat in
	BYOND's memory, so the game calls `replay_recorder_chat` and
	`replay_recorder_client` itself. They do nothing while not recording. What
	each player sees needs no call: the recorder reads every connected client
	itself, ckey included.
- **A mob can be named for the viewers.** `replay_recorder_mob_name(mob, name)`
	makes the viewers show `name` where they would show the mob's own name (the
	follow menu), for a game whose mobs look like "a tall man" and keep the
	character's name elsewhere. The desktop viewer's "in-game names" checkbox also
	shows what the mob looks like, beside it. An empty `name` takes it back, a
	deleted mob loses it, and a recording does not keep a name given before it
	started, so the game names its mobs again after `start`. A name given to a
	mob deleted in the same tick is dropped, and one given to the mob that took
	its slot is kept.
- **Pictures in chat are saved when the message goes out.** An `<img>` whose
	src is `\ref[obj or mob]` or `\ref[icon file]` gets what it showed right
	then written to the file
	([Chat](../../docs/replay_format.md#chat)). So the ids BYOND freed since the
	last tick are released first, in the same message's records, or a picture
	could name an id that now means something else. A browser asset's URL
	(`icon2html`'s `asset.<hash>.png`) is just a filename, so the game has to
	call `replay_recorder_asset(url, resource)` when it registers one. That
	call works whether or not anything records, since most assets are
	registered before a recording starts.
- **Hiding ckeys is optional.** Pass a non-empty `ckey_key` to `start` and the
	file holds an alias (`anon1`, `anon2`, ...) wherever it would hold a ckey:
	Client events, each player's View, and who a chat message reached. Each
	ckey is sealed under the key in an Alias record
	([Hidden ckeys](../../docs/replay_format.md#hidden-ckeys)), and the browser viewer
	and `replay-native` show the real ckeys once they are given the same key. With no key, ckeys are
	written as they are. **Not hidden:** chat text and html, markers, and mob
	names (the ones from `replay_recorder_mob_name` too), since a player's ckey
	can appear in any of them. The key is not in
	`status`, the header or any log line, and should be long and random.
- The first tick writes the whole map. After that, each tick writes only
	what changed.
- The game thread encodes each tick and hands the bytes to a writer thread,
	which reads them back one record at a time, writes them out as v8 records
	and compresses them into pieces of 16 MiB zstd frames at level 8 with a
	4 MiB window ([Pieces and frames](../../docs/replay_format.md#pieces-and-frames)). That costs
	it about 17 MiB for the whole recording; while more
	than a quarter of `budget_mib` waits, a new frame starts at level 3, about
	four times as fast. When more than `budget_mib` (64 by
	default) was already waiting before a tick, the recording ends itself with
	"writer fell behind" (`writer_behind` in `status`). A tick bigger than the
	budget does not count against itself. The game thread does not wait for
	the writer then: the writer finishes what is queued on its own, so a world
	that exits first loses the end of the file. A disk error in the writer ends
	the recording with `writer_error`, and `status` carries the error. It does
	not drop ticks, because each tick depends on the one before.
- A panic inside the recorder ends the recording with "recorder error"
	rather than taking DreamDaemon down.

### Recording into the icon pack

`replay_recorder_start`'s last argument, `icon_pack`, names a file beside the recording (letters,
digits, `.`, `_` and `-`, not ending in `.replay`). It is `"icons.pack"` unless the caller passes
another name, and `""` keeps every icon inside the round. With a name, a compiled `.dmi` or sound
file that an earlier round already put in that pack is written as a
StoredResource pointer instead of its bytes, the same result `replay-dump repack --share-icons`
gives afterward ([Sharing the compiled icons between rounds](#sharing-the-compiled-icons-between-rounds)),
with nobody running it. The first round on a new pack keeps every icon inside and fills the pack.
The next round on the same game build points into it, and a new build adds only its changed icons.

- **The game thread only sets a flag.** `resource::ensure` marks a tick that wrote a compiled
	`.dmi` or sound file. The rest happens on two other threads.
- **The writer thread swaps icons only in marked ticks.** It swaps each icon the pack holds for a
	StoredResource and hands the icons the pack lacks to the pack worker. It skips this for a
	tick when more than half of `budget_mib` is waiting,
	so the pack can never be the reason a recording ends with "writer fell behind". At the first
	marked tick it waits up to 3 seconds (less once a quarter of `budget_mib` is waiting) for the
	pack worker's first look at the pack, because that
	tick names most of a round's icons.
- **The pack worker owns the pack file.** It runs in the OS's background mode (on Windows that
	takes the thread from CPU priority 0 to -4 and its disk priority from normal to very low, as
	read back from a probe thread, and on Linux nice 19 for that thread alone, with disk priority
	unchanged) and only tries the lock.
	While `replay-dump repack` or another server holds it, the icons stay inside the round and the
	worker tries again every 5 seconds. It syncs what it appended before any round may point at it.
	Nothing waits for it, and a stop does not join it.
- **A pack that ends in half an entry** (a server killed mid-append) is repaired by the worker. It
	hashes every whole entry in front, saves the cut-off bytes beside the pack as
	`<pack>.torn-<byte>`, and cuts the file there. If any earlier entry fails its hash, the pack is
	left as it is, `status` reports `pack_error`, and the round keeps its icons inside.
- **`status` reports** `icons_stored`, `icons_inline` and `pack_error`.
- **Only `crates/replay-native` opens these rounds**, with the pack beside the round.
	`replay-dump repack --share-icons` leaves them alone, since their header names a pack already.
	Roll out in the order under "Sharing the compiled icons between rounds": viewers first.

## Load it after byond-tracy

The recorder hooks `send_maps`, and so do byond-tracy and dmeow built with
its `tracy` feature. Each finds BYOND's functions by matching their first
bytes, and a hook overwrites those bytes.

- **byond-tracy (or dmeow) first, then the recorder:** both work. The
	recorder finds `send_maps` through the one place that calls it, which no
	hook touches, and its hook stacks on top of tracy's. Tested live on
	Windows and Linux.
- **The recorder first:** tracy's init fails with `send_maps: no match`, and
	the recorder keeps working.

This library links byond-tracy in ([byond-tracy README, Four ways to load it](https://github.com/auxtools/byond-runtime/blob/main/crates/byond-tracy/README.md#four-ways-to-load-it)).
DM starts that copy by calling `auxtools_init` on this library, and it has to
do so before the first `replay_recorder_start`. The game trees do that in
`/world/proc/Genesis`.

With byond-tracy loaded, each tick also shows in Tracy ([byond-tracy README, Where zones come from](https://github.com/auxtools/byond-runtime/blob/main/crates/byond-tracy/README.md#where-zones-come-from)):
a `replay tick` zone just before `send_maps` inside `server_tick`, holding
`replay atoms`, `replay turfs`, `replay vis_contents`, `replay clients` and
`replay animations`. Compare its total against `server_tick` for the
recorder's share of a tick. The recorder looks for byond-tracy's
`byond_tracy_replay_begin` and `byond_tracy_replay_end` exports in every
loaded library each time `start` runs, so the profiler can be this library's
own copy, `byond_tracy.dll`, `prof.dll` or dmeow built with its `tracy`
feature, and it has to be loaded before `start`. With none loaded the zones cost nothing. The
hooks' own work (frees, `flick`, `animate()`) gets no zone and stays in the
self time of whatever proc caused it. The writer thread has none either.

The hooks go in on the first `start` and stay. A stopped recorder costs one
flag check per hooked call.

## In a game tree

`game-codebases/Monkestation-replays` records every round, on Windows and
Linux:

- `code/modules/replays/replay_recorder.dm` is this crate's
	`replay_recorder.dm` without its DLL-name block, which `code/__DEFINES/replays.dm` holds
	instead. After changing the crate's file, make the same change there by hand.
- `replay_recorder_control.dm` beside it starts a recording into
	`data/replay/round-<round id>.replay` (`<unix time>.replay` with no
	database; a restart in the same round adds `-2`, `-3`), hiding ckeys when
	the `REPLAY_CKEY_KEY` config entry is set, in `/world/New()` right after `ConfigLoaded()`, which is
	where the round id gets assigned, naming the codebase
	`"monkestation"` (the viewers pick their built-in plane masters by it:
	`cubes/monkestation.mjs` in the browser, `src/planecube.rs` in replay-native), stops it in `/world/Reboot()`
	before the hard-reboot branch and in `/world/Del()`, and adds three admin
	verbs (start, stop, status). A missing library or one that fails to load
	logs a line and the server boots without recording. It names `icon_pack = "icons.pack"`, so a
	library with the icon pack code keeps the compiled icons in `data/replay/icons.pack`
	([Recording into the icon pack](#recording-into-the-icon-pack)), and an older library
	ignores the argument.
- `SSchat.queue` and `send_immediate` record every `to_chat` that is not
	`confidential`. OOC and `dispatch_announcement_to_players` add one copy to
	the everyone feed. `client/New`, `client/Destroy` and `mob/Login` record the
	client events.
- `/datum/asset_transport/proc/register_asset` names each asset's URL and
	resource to the recorder (through `replay_record_asset`, which skips the
	call when the library is missing).
- `replay_recorder.dll` and `libreplay_recorder.so` sit at the tree root. They
	carry byond-tracy too, so there is no separate tracy library.
- `/datum/tracy` (`code/modules/debugging/tracy.dm`) drives byond-tracy
	through `code/modules/debugging/byond_tracy.dm`, a copy of that crate's
	`byond_tracy.dm`, with `BYOND_TRACY_DLL` defined in
	`code/__DEFINES/misc.dm` as the recorder's library. It starts in `/world/proc/Genesis`, before the
	recorder, which is the order [Load it after byond-tracy](#load-it-after-byond-tracy)
	needs. The admin verb that starts it midround comes after the recorder, so
	it fails with `send_maps: no match`.

Chat written straight to a client with `<<` or `SEND_TEXT`, without
`to_chat`, is not recorded.

`game-codebases/crimson-grid-replays` carries the same hooks, laid out its own way:
the module `modular_vcg/modules/replays/` holds both `.dm` copies and the
control file, and its readme lists every core file it changes. It names
its codebase `"tgstation"`, so the viewers draw with tgstation's plane masters,
and names `icon_pack = "icons.pack"` too.
Build into it with `build_production.ps1 -Tree <crimson-grid-replays>`.

## Building to ship

```powershell
pwsh -NoProfile -File crates/replay-recorder/build_production.ps1 -Tree <game-tree>
```

On a Linux host, `bash crates/replay-recorder/build_production.sh --tree <game-tree>` does the same
with `--target windows|linux`, building the DLL through `cargo win` (clang-cl with MSVC under Wine).

Builds the recorder, with byond-tracy
([byond-tracy README](https://github.com/auxtools/byond-runtime/blob/main/crates/byond-tracy/README.md)) linked in, for both platforms and copies the
two libraries into `-Tree` (`-Target Windows|Linux` builds one platform). The two builds share one build ID. The
Linux half runs `build_linux.sh` through WSL, which builds in a Debian 12
container so the `.so` needs no glibc newer than 2.36. The `.pdb` and the
unstripped `.so` go under `dist/symbols/<build id>/`, the same id every replay
names in its header.

## Reading a recording

```bash
replay-dump stats data/round.replay     # counts, sizes, tick costs, rule violations
replay-dump records data/round.replay --tick 12 --kind atom
```

A recording made with a ckey key prints aliases; `--key <key>` on `records`
prints the ckeys instead, and fails with "wrong key" if it is not the key.

`stats` exits non-zero when the file breaks one of its rules
([Rules a tick follows](../../docs/replay_format.md#rules-a-tick-follows)). To watch one, open it
in the browser viewer ([tools/replay-viewer](../../tools/replay-viewer/README.md)).

## Making a finished recording smaller

```bash
replay-dump repack data/round.replay    # in place; --level 12 is the default
```

A v8 recorder already writes long zstd frames at level 8 and the compact v8
records, so `repack` is for rounds recorded before v8 and for moving icons into
a pack. It reads a file of any version and writes it again as v8, one 16 MiB
frame at a time at level 12 with a 16 MiB lookback. Three Monkestation rounds
recorded as v7 went from 446.2, 243.8 and 125.5 MiB to 207.1, 127.5 and 84.3
MiB, their compiled icons still inside, in 17 to 62 s each.

- **It refuses a file with no End record**, since the round may still be
	recording. `--unfinished` repacks one anyway (a crashed round) and leaves out
	a last piece that was cut short. A damaged piece before the end stops it
	either way.
- **It checks before it replaces.** It writes `<file>.repack.tmp`, reads that
	and the original again from the start, requires the header it meant to
	write and the same records tick by tick, compared bit for bit after
	`codec::normalize` (the only change v8 makes to a record: release runs
	sorted, 16-bit lighting matrices, an animation step's leftover sequence id
	and slice delay), and only then renames over the original. Any failure
	deletes the temp file and leaves the original alone.
- **A leftover `<file>.repack.tmp` means a repack is running or was killed.**
	A second run on the same file refuses until it is gone.
- **A v8 round is a no-op** unless `--share-icons` asks to move its icons and
	they are still inside, so a cron job can run over the whole folder every
	night.

```bash
flock -n /tmp/replay-repack.lock find /path/to/replays -name '*.replay' -mmin +30 \
	-exec nice replay-dump repack --unfinished {} \;
```

The `-mmin +30` is what makes `--unfinished` safe there: a recording being
written changes at least once a second. `build_linux.sh` ships a stripped
`dist/replay-dump` built in the same Debian 12 container as the library, so it
needs no newer glibc than 2.36. Do not repack a file a viewer is still
downloading ([Hosting recordings](../../tools/replay-viewer/README.md#hosting-recordings)).

### Sharing the compiled icons between rounds

```bash
replay-dump repack data/round.replay --share-icons icons.pack
```

The compiled `.dmi` files are about a quarter of a repacked Monkestation round,
and every round on one game build carries the same ones. `--share-icons NAME`
moves them into `NAME`, an icon pack in the recording's own folder (letters,
digits, `.`, `_` and `-` only, since a browser finds it by URL), and leaves
a 50-byte stand-in for each. Fonts and icons made at run time stay inside. The
round comes out v8 with the pack named in its header
([StoredResource and the icon pack](../../docs/replay_format.md#storedresource-and-the-icon-pack)). The
recorder can fill the pack itself while it records
([Recording into the icon pack](#recording-into-the-icon-pack)).

- **Only `crates/replay-native` reads a converted round**, and only with its
	pack beside it. The browser viewer in `tools/replay-viewer` refuses one.
- **Never rewrite, trim or replace a pack.** Rounds hold byte offsets into it.
	It only grows: each run adds the icons it has not seen, so a new game build
	adds its changed icons. A new name starts a new pack.
- **Everything is checked before the round is replaced.** The run reads every
	moved icon back out of the pack, checks its SHA-256, puts the original
	record back and requires the original records. An icon already in the
	pack is checked the same way, never trusted. A failure leaves the round
	alone; icons already added stay in the pack as unused entries.
- **A pack that does not end on a whole entry is refused**, with the byte where
	its last whole entry ends. A killed run can leave half an entry there. Cut
	the file back to that byte by hand only when you know a killed run caused it
	(`truncate -s <byte> icons.pack`): a damaged length in the middle looks the
	same, and cutting there destroys icons rounds still point at.
- **Runs on the same pack wait for each other** (the pack is locked from
	the start of the run until the round is renamed).
- **Already converted is a no-op**, so the nightly job can carry the flag. A
	round of any version converts, one recorded before v4 included.

Turn it on in this order, since a viewer from before it refuses v5 (and a
viewer or `replay-dump` from before v8 refuses a v8 round, so the same order
holds when a new recorder goes into a game tree):

1. Ship the viewers: the desktop `replay-native` exe, and `crates/replay-native/web/pkg`
	wherever the page is hosted, with the pack served from the folder the
	recordings are served from.
2. Put the new `replay-dump` on the server.
3. Add `--share-icons icons.pack` to the cron line.

## How it finds what changed

Once per tick, at the top of BYOND's `send_maps`:

1. **Objs and mobs:** every atom has a change counter (a `u16` BYOND bumps on
	every visual change), and the recorder re-reads only the atoms whose counter
	moved. That catches `dir`, moves into containers and changes inside them,
	which BYOND's own changed-atom sets miss.
	How it finds them:
	- **Linux** (`src/atom_notes.rs`): BYOND bumps the counter in 19 places and
		puts a new obj or mob into its table in 2. The recorder patches each of
		those 21 instructions (`crates/inline-hook`) to write the atom's address,
		or the new slot id, into a ring first. The tick reads the slots the
		rings name, plus the slots the free hooks named, in slot order, so it
		writes the same records reading every slot would. An address becomes a
		slot through a map the recorder keeps of what each slot held last tick.
		The first tick reads every slot, and so does a tick after a ring got more
		than 65,536 notes.
	- **Windows:** reads every slot's counter, every tick.

	`REPLAY_ATOM_SCAN` in DreamDaemon's environment, read at each start,
	picks the Linux mode: `hooks` (the default), `sweep` (read every slot like
	Windows and patch nothing; the way out if the patches misbehave) or `check`
	(read the noted slots, then compare every slot with what the recorder
	holds and stop the recording on any difference). Anything else, or `hooks`
	or `check` on Windows, makes `start` fail. Once a start in `hooks` or
	`check` mode has patched BYOND, the patches stay until the process exits.

	An atom the scan reads is written as an `Atom` record unless it is not on a
	turf, is the same atom as last time, and its record hashes the same as the
	one last written (`atoms_skipped` in `status` counts
	these). BYOND moves the counter for changes the record does not hold, such as
	a `vis_contents` edit or a particle var. Two cases always write. An atom on a
	turf does, because a reader orders a tile from the `next` links written in
	the tick, and a neighbor arriving changes an atom's link without moving its
	counter. An atom whose appearance ID was freed this tick does too, because
	that ID may now mean something else and its holder has to show it again.
2. **Turfs:** read the appearance id of each cell the two turf hooks noted
	this tick in cell order, and write the cells whose id differs from last tick's. On the
	first tick and after the map changes size (new `maxx`, `maxy` or cell count,
	or a new cell array), read every cell instead. A cell whose id is the same
	but was freed and given to a new look since last tick is written again too.
3. **`vis_contents`:** every change to an obj's or mob's list moves its
	counter, so step 1 already re-reads those holders. Every change to a turf's
	list puts the cell in BYOND's changed-cell set, which `send_maps` empties
	right after the recorder runs, so the recorder reads the lists of the cells
	in it. A list is written only when it differs from the last one written.
	After the map changes size, cell numbers mean something else, so every list
	is written again. A list can name an `/image` (a mechcomp teleporter's
	glow); the recorder counts the lists that name each image and step 4 keeps
	those images like listed ones. The tick holds these records back and writes
	them after step 4, so the `Image` is in the file before the list that names
	it.
4. **Clients** (`src/clients.rs`): every connected client's view, eye and
	pixel offsets, and its mob's sight vars are read every tick. `client.screen`
	and `client.images` are walked in DM's order only when the
	`client_set_insert` / `client_set_erase` hooks reported an edit on that
	container, or when the client/mob pairing is new or changed. Held images are
	reference-counted across all client lists and `vis_contents` lists, and only
	newly listed images, images named by `image_notify_clients` or
	`image_delete`, or all held images on a map resize are read out of BYOND's
	image table. Each is compared in place with what the file last said and
	written when it differs, or when it or something it names was freed this
	tick, since the same number may now mean something new. An image that two
	clients list, or a client and a `vis_contents` list name, is read once, and
	it is dropped only when its reference count hits zero. The buffers one tick
	reads into are the ones the next tick reads into. A changed `client.images`
	list goes out as an `ImagesEdit` (what left, and what went in at which
	position) when that is shorter and rebuilds the new list exactly, and as the
	whole list otherwise.
5. **Particles** (`src/particles.rs`): setting an obj's or mob's `particles`,
	or any var of the set it holds, moves the atom's counter, so step 1 already
	re-reads those atoms. For each, the recorder calls BYOND's own particle-set
	writer (`particles_write`, the one that builds what a client gets) into a
	message of its own, and writes the bytes when they differ from the last ones
	written. Step 1 also reads each atom's link to the next thing on its tile,
	which keeps a tile's draw order
	([Atom](../../docs/replay_format.md#atom)).
6. **Appearances and strings** go into the file the first time something
	shows them, and only their ids after that.
7. **Icon files** go in the same way, the first time an appearance, a filter,
	a particle set or a flick names one, so a recording plays back without the world's files.
	That covers the ones compiled into the world and the ones made at run time
	(generated clothing, hair, anything from `icon()`): `resource.rs` looks the
	id up in BYOND's resource cache
	and copies the bytes out of `<world>.rsc` or `<world>.dyn.rsc` through
	BYOND's own open `FILE*`, putting its read position back after. An op list's own sources go in first. A read that
	fails writes no Resource record. The appearance, filter or flick that names
	the icon is written as usual, and the icon goes on a list that is tried
	again every 32 ticks until it reads; `replay-dump stats` reports the gap
	meanwhile. With an icon pack named, the writer thread turns the compiled ones the pack
	holds into pointers ([Recording into the icon pack](#recording-into-the-icon-pack)).

A **flick** leaves nothing on the atom. BYOND builds the whole message for it
in one shared buffer and sends it to every client, so a hook on the function
that builds it copies the target, the state and the icon out of that
buffer once the build succeeds. `status` counts flick messages it could not
read as `bad_flicks`.

An **`animate()`** is a chain of steps on the target, and `src/animation.rs` writes the
whole chain whenever it differs from the last one written. It reads the chain
of:

- every target the hook on `animate_add_step` saw this tick (every
	`animate()` ends there). An image that neither a client list nor a
	`vis_contents` list names is not in the file, so an `animate()` on one is
	dropped;
- every obj and mob step 1 re-read, which on the first tick is all of them;
- every turf on the first tick and after a resize;
- every image whose record step 4 wrote this tick, since its chain can start
	before anyone lists it;
- every finite chain whose head `chain_end` (`node + 36`) is within 0.5 ds of
	BYOND's 3.5 ds expiry sweep (`world.time - 3.0 >= chain_end`), kept in a
	min-heap so loop-forever chains (`chain_end < 0`) and chains that have not
	finished yet cost nothing per tick. On Linux the sweep goes through
	`animation_chain_clear`, which the `animate_add_step` hook never sees;
- every turf in `changed_cells` that already has a live chain.

A chain is compared and written without bit `0x8000_0000`, which BYOND sets on an image chain's
first step just before it sends the image to a client, and with `sequence_id` 0 on a step that
joined a sequence, where BYOND leaves whatever the memory held.

`status` counts `animate_add_step` calls on a target it does not know as
`bad_animate_targets`.

Fourteen hooks: the tick, the flick, `animate()`, three for turfs, four for
client lists and images, and four that keep the rest right when BYOND reuses an
id. Areas need no hook of their own: the tick reads every area's appearance
from BYOND's area table, one read per area. What that costs on a station map
has not been measured.

| Hook | Why |
|---|---|
| `send_maps` | The tick boundary |
| `turf_set_appearance` | Every turf var set that changes the look ends here, `dir` included. It notes the cell |
| `turf_replace` | `new /turf/x(T)` and `del(T)` change the cell without the one above. It notes the cell before calling through, and the tick reads the new id |
| `turf_notify_clients` | Every writer of a cell calls it, and it is the only one that sees a cell change area: `area.contents += T`, `new /area/x(T)` and deleting an area move cells without either function above. It notes the cell |
| `appearance_slot_free` | An appearance id is free and can come back as something else |
| `string_id_freelist_push` (Windows) / `string_release` (Linux) | The same for strings |
| `obj_free`, `mob_free` | `del A; B = new` puts B in A's slot, often at A's address too, with the same counter. Only the free says the slot changed hands |
| `flick_build_message` | The flick hook above. It calls through first and reads the message only when the build returned true |
| `animate_add_step` | The targets whose animation changed. It calls through first, so the tick reads what the call left |
| `image_notify_clients` | Every change to an existing image's appearance, attachment or `vis_contents` ends here. It notes the image id |
| `image_delete` | An image slot is free and may be reused in the same tick. Reports before calling through |
| `client_set_insert`, `client_set_erase` | Every add to or removal from a client's `client.screen` or `client.images` container. Notes the container address when a node is inserted or erased |
| `send_message_to_client` | Sounds: `client << sound` builds a type-109 message and sends it to each client at once, not with the map. It calls through first and, when that client was sent the message, copies a sound's bytes with the client's mob (`sound.rs`). Found by its own signature in `symbols.rs`, not the catalog |

On Linux, the 21 atom note patches from step 1 come on top of these.

Every hook only notes what happened and calls through. The tick reads the
notes. The recorder calls into BYOND from the tick only: the particle writer,
`get_misc_by_id`, the two resource lookups, and reads through BYOND's open
resource file. A tick from `send_maps` runs between procs, so a malformed
particle value makes the writer print a runtime error, not throw. The last tick
a stop runs is inside DM's call, where it would throw, so that tick writes no
particles.

Overlays, underlays and filters need no hook: they are copied whole into each
appearance's record, and BYOND never changes an appearance's lists in place.
`vis_contents` needs none either (step 3).

## Testing

`run_probe.ps1` (Windows, pwsh 7) and `run_probe.sh` (WSL) build the DLL, run
`test/probe.dm` under DreamDaemon, and check the recording with
`crates/replay-format/tests/probe_world.rs`. The world makes one kind of
change per tick and marks it. The test checks each change shows up, decoded,
in its marked tick. There are 82 cases:

- **Atoms:** `icon_state`, `dir`, `loc = null`, into a container, `del`,
	`appearance =`, `pixel_x`, overlays, `underlays += null`, a mob.
- **Turfs:** `icon_state`, `overlays +=`, `color`, `dir`, `appearance =`, a
	turf replaced in place with another type, and `del`. Each one has to be in
	its own tick, so it fails when the hook for its path is off.
- **Filters:** one of each of the 14 types with its own values, every slot
	checked against what DM set, and a rays and a color filter given no color.
- **`world.time`:** the marked tick's `world_time` is what DM read. Every
	tick's `world_time` also has to be at or after the one before it.
- **Ids and slots reused:** an appearance id and a string id reused in one
	tick, an obj and a mob slot reused in one tick, 10,000 renames in one tick, and an appearance id reused on an obj inside a
	container (an atom that looks unchanged still has to be written there).
- **Flicks:** a state, an icon file, an `/icon` datum, a turf, a mob, and a
	flick on an obj deleted in the same tick, which must not be written. A flick
	on an image needs a client listing it, so the player scene has it.
- **Particles:** a set given to an obj (its color and icon checked byte for
	byte), one var of it changed in place, the same set given to a mob, a var
	changed while both hold it, `particles = null`, and the set deleted. The
	in-place cases are the ones that need BYOND's change counter to move.
- **Tile order:** four ticks that each leave a tile's objs in an order other
	than slot order (a freed slot reused, leaving and coming back in one tick,
	one leaving from the middle, a newcomer arriving while the tile's only obj
	leaves and comes back), each checked against DM's own
	`for(var/obj/thing/O in T)`.
- **`vis_contents`:** obj and mob holders with `+=`, `-=` and `Cut()`, a turf
	holding an obj and a turf, an obj inside a container (which writes no `Atom`
	record for it), a member deleted while an obj and a turf hold it,
	and a turf replaced in place (it keeps its list). A turf list set before
	the recording starts has to come from the first tick's full read.
- **`animate()`:** steps, `loop`, easing and a `tag`; `PARALLEL`, `CONTINUE`,
	a call that replaces a running chain, `END_NOW`, `animate(A)`, `END_LOOP`,
	`SLICE` and `RELATIVE`; a mob and a turf; a chain started before the
	recording; a finished chain cleared by BYOND's sweep with no `animate()`
	call; and an animated obj deleted. Every start time is checked against
	DM's own `world.time` and `delay`.
- **Chat pictures:** an obj with an overlay, deleted before any tick sees it,
	whose appearance still has to be in the file before the message; an icon
	file with a url-encoded state, a dir and a frame; an asset named before the
	recording started; and an asset nobody named, which gets no picture. Three
	cases cover freed ids: a picture of an obj that took a freed appearance id,
	one whose state took a freed string id, and two chats before one tick.
- **The rest:** the map growing (turf lists and a turf's animation come again
	under their new cell numbers), chat (with an html longer than 65,535 bytes), chat sent right
	before `stop` (which runs one last whole tick, so a look the chat freed is
	written again), and client events (with an obj passed as the mob, which must
	fail), and mob names (one given to a mob deleted in the same tick must not
	be written, the mob that takes its slot gets only its own, and one taken
	back leaves none).

The icon pack has four unit tests in `src/writer.rs` (`cargo nextest run -p replay-recorder`),
each driving a real writer and pack worker on temp files. A second round points into the pack
and expands back to the first round's records. A pack another handle holds locked leaves the
icons inside, and they land in the pack once it is free. Half an entry at the end is cut off and
kept beside the pack. A damaged earlier entry plus half an entry leaves the pack byte for byte as
it was. Each guard was broken in turn and its test went red: a stored offset one byte off, the
hash check before the cut, retrying a busy lock, and the wait for the worker's first look. The
backlog skip has no test, since it needs the writer to be behind at an exact moment. The test
worlds pass `icon_pack = ""`, so `run_probe`, `run_playback` and `run_player` check that the
pack-off path is unchanged.

The probe and player worlds record with a ckey key (`replay-test-key`, also in
`crates/replay-format/tests/common/mod.rs`). Their tests fail if any ckey is
written in the clear or no field turned out to be an alias, then read the
recording with the aliases swapped back. `test/playback` records without a
key, so its tests still see the plain `alice` and `bob`.

It also fails if any free arrives on another thread, any flick message could
not be read, or `animate()` named a target kind the recorder does not know.

`test/demo` is a second world, with real icons. Nothing changes after the
first tick except one flick at login, and it also holds an obj's and a turf's
`vis_contents`. `tools/replay-viewer/check_demo.ps1` records it and compares a
picture of the recording with DreamSeeker's own picture of the same world
([Checking it](../../tools/replay-viewer/README.md#checking-it)).

`test/side` is the same with `map_format = SIDE_MAP` and objs placed so that
sorting by footprint draws them the other way round from sorting by layer, some
with `bound_height` or `bound_y` set. `check_demo.ps1 -Scene side` compares it.

`test/player` needs a real client, so `run_player.ps1` hosts it with
seeker-ctl's hidden DreamSeeker and walks it through its stages: a client
whose eye, view, `pixel_x`, sight, screen (a plane master, a relay, a HUD
button showing an obj that is nowhere) and images are all set, then
`EYE_PERSPECTIVE`, a flick on a turf and one on a listed image, the relay removed and the button deleted, an image removed
and the other changed, the removed one (animated since before the recording)
listed again with its animation, an `animate()` on a listed image whose
record does not change (only the hook finds that chain), eight images added at
once, one added and one dropped from the middle (each written as an
`ImagesEdit`, which has to rebuild DM's own list order), an image that only an
obj's `vis_contents` names, added and then dropped, and the client moved to
another mob.
`crates/replay-format/tests/player_view.rs` checks each stage's records
against DM, and that the world never called `replay_recorder_client`, so the
View's ckey was the only way to find the player. `run_player.ps1 -Linux`
hosts the same world on WSL's DreamDaemon with `libreplay_recorder.so`
(`run_player.sh`), and the Windows client joins it with `seeker-ctl start
--url`. Pointing `clients.rs` at the mob's offset for the eye fails it. The
cases that need slots reused in one tick are `clients.rs`'s own unit tests;
BYOND keeps an image's old appearance alive past the tick, so the scene
cannot make one image take its old appearance id back.

`test/playback` is a fourth, for the viewer: three mobs walking, two
players faked through `replay_recorder_client` (one switches mobs, one logs
out), chat for each, and a marker every tick with each player's tile. It also
holds seeker-mcp's 70 test icons made at run time (its `ddmiworld`, with its
`base.dmi` and `over.dmi`), each also saved by the server with `fcopy()`, plus
one built from another made-at-run-time icon, a `.dmi` read at run time, a
mob whose overlay was made at run time, a flick of a made-at-run-time
icon, and three animations (a fast fade, a delayed turn with a parallel
shift, and a loop `END_LOOP` stops), whose start times `replay-view`'s tests
check against DM's. `run_playback.ps1` and `run_playback.sh` record it and run
`replay-view`'s tests on it. They set `REPLAY_FRAME_BYTES=1`, which ends a zstd
frame with every piece the writer writes (16 MiB of records otherwise): a viewer
can only resume reading where a frame starts, and the seeking tests need more
places to resume from than one frame gives. The viewer has to rebuild every one of those
icons to the server's own pixels: exactly on Windows, and on Linux all but
three the Linux server's x87 math rounds differently (`map`, `turn45`,
`turn_eight`; 1, 8 and 48 pixels, the counts seeker-mcp measured too).

`test/filters` is a fifth, for the native viewer: 48 objs on a floor, each with
one filter type or one variant of it (flags, color spaces, a mask or map from
an icon or from a render target), a relay with a filter, a KEEP_TOGETHER group
with one, and two `animate()`s of a filter's fields. Nobody connects, and it
has no test of its own: `tools/replay-viewer/check_demo.ps1 -Scene filters`
records it and checks the native viewer against the browser's picture
([Checks](../replay-native/README.md#checks)).

`test/stress` is for timing, not for checking records: one client with 466
screen objs and 5,000 listed images, and every second tick 50 images and 200
objs change their look and 10 objs are deleted and made; every 10th tick one
listed image is swapped for another; and 50 objs that carry a particle set move
every tick, so the recorder writes each set out again every tick
(`PARTICLE_MOVERS`). `run_stress.ps1 -Runs 5` (and `-Linux`,
through `run_stress.sh`) builds release, records it under a hidden client that
many times and prints each run's `replay-dump stats`: the `other ticks:
median ... p90 ...` line is the number, and the per-kind record table is the
check that a change wrote the same file, since the world uses no `rand()`.

Each mechanism above was switched off in turn and the matching cases failed:
for `vis_contents` and flicks, the changed-cell read, the re-send after a
resize, and dropping a flick whose obj was then deleted. For animations: the
re-read of chains already in the file (the sweep case fails on Linux), the
hook (the turf case fails; an obj or mob is still caught by its counter), and
the re-read atoms (the case started before the recording fails).
For the atom records left out, checked on Windows: removing the skip fails the container
`vis_contents` case, removing the rule that an atom on a turf always writes fails
the tile-order case where a newcomer arrives as the only obj leaves and returns,
removing the freed-appearance rule fails the container appearance-reuse case,
writing the leftover `sequence_id` fails the joined steps of the first two
`animate()` cases, and zeroing the id of the first step after a slice fails the
`SLICE` case.
On Windows the old atom's address happened to differ in the slot-reuse cases,
so those are caught without the free hooks too. On Linux the address is
reused, and the free hooks are the only thing that catches them.

The Linux atom notes get the probe three times: `run_probe.sh` as is, with
`REPLAY_ATOM_SCAN=check` (every tick but the first checks every slot), and
with `REPLAY_ATOM_SCAN=sweep`. The probe and stress worlds print how many ticks
read the noted slots and how many read every slot (`atom_hook_ticks` and
`atom_sweep_ticks` in `status`, with `atoms_skipped` beside them); a `check` run
also prints it to standard error when it stops. Under `check`, leaving out the 4 link and unlink patches
missed an obj's move, leaving out `create_obj`'s missed a new obj, and a ring
cut to 4 notes read every slot on 5 ticks instead of 1 and still passed.

Run both; a change needs the two to pass:

```powershell
pwsh -NoProfile -File crates/replay-recorder/run_probe.ps1 -ByondBin <byond-bin>
./crates/replay-recorder/run_probe.sh
pwsh -NoProfile -File crates/replay-recorder/run_player.ps1 -SeekerCtl <path-to-seeker-ctl>
pwsh -NoProfile -File crates/replay-recorder/run_player.ps1 -Linux -SeekerCtl <path-to-seeker-ctl>
pwsh -NoProfile -File crates/replay-recorder/run_playback.ps1 -ByondBin <byond-bin>
./crates/replay-recorder/run_playback.sh
```

Keep the BYOND pager running, or `dd.exe` never exits.
