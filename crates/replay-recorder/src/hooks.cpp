// Stand-ins for the BYOND functions the recorder hooks. Each one tells the
// Rust side what happened, then calls the original through retour's
// trampoline. The free hooks report before calling through: the obj and mob
// frees run Del() on their contents, and DM code in there can hand the same id
// out again before the original returns.
//
// They are C++ because some of the originals are not plain cdecl on every
// platform, and a C++ function pointer type says so where Rust cannot.

#include <cstdint>

#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#else
#include <pthread.h>
#endif

// Must match the KIND_ constants in releases.rs.
static const uint8_t KIND_APPEARANCE = 0;
static const uint8_t KIND_STRING = 1;
static const uint8_t KIND_OBJ = 2;
static const uint8_t KIND_MOB = 3;

extern "C" {
	void *replay_recorder_send_maps_original = nullptr;
	void *replay_recorder_appearance_slot_free_original = nullptr;
	void *replay_recorder_string_free_original = nullptr;
	void *replay_recorder_obj_free_original = nullptr;
	void *replay_recorder_mob_free_original = nullptr;
	void *replay_recorder_flick_original = nullptr;
	void *replay_recorder_animate_original = nullptr;
	void *replay_recorder_turf_set_appearance_original = nullptr;
	void *replay_recorder_turf_replace_original = nullptr;
	void *replay_recorder_turf_notify_original = nullptr;
	void *replay_recorder_image_notify_original = nullptr;
	void *replay_recorder_image_delete_original = nullptr;
	void *replay_recorder_client_set_insert_original = nullptr;
	void *replay_recorder_client_set_erase_original = nullptr;
	void *replay_recorder_client_send_original = nullptr;

	void replay_recorder_tick(uint32_t thread_id);
	void replay_recorder_note_turf(uint32_t cell, uint32_t thread_id);
	void replay_recorder_note_free(uint8_t kind, uint32_t id, uint32_t thread_id);
	void replay_recorder_note_flick(uint32_t thread_id);
	void replay_recorder_note_animate(uint32_t tag, uint32_t id, uint32_t thread_id);
	void replay_recorder_note_image_dirty(uint32_t id, uint32_t thread_id);
	void replay_recorder_note_image_free(uint32_t id, uint32_t thread_id);
	void replay_recorder_note_container_dirty(uintptr_t container, uint32_t thread_id);
	void replay_recorder_note_client_send(uint32_t client, uint32_t thread_id);

	uint32_t replay_recorder_thread_id() {
#ifdef _WIN32
		return GetCurrentThreadId();
#else
		// pthread_t is an unsigned long, 32 bits on i686
		return static_cast<uint32_t>(pthread_self());
#endif
	}
}

using VoidFn = void (*)();
using IdFn = uint32_t (*)(uint32_t);

extern "C" void replay_recorder_send_maps_hook() {
	replay_recorder_tick(replay_recorder_thread_id());
	reinterpret_cast<VoidFn>(replay_recorder_send_maps_original)();
}

#ifdef _WIN32
// thiscall (manager in ecx, id on the stack, `retn 4`). MSVC will not put
// __thiscall on a free function, but fastcall's ecx plus a callee-popped stack
// is the same thing once edx is a dummy.
using AppearanceSlotFreeFn = uint32_t(__fastcall *)(void *, void *, uint32_t);
static uint32_t __fastcall appearance_slot_free_hook(void *manager, void *edx, uint32_t id) {
	replay_recorder_note_free(KIND_APPEARANCE, id, replay_recorder_thread_id());
	return reinterpret_cast<AppearanceSlotFreeFn>(replay_recorder_appearance_slot_free_original)(manager, edx, id);
}
#else
using AppearanceSlotFreeFn = uint32_t (*)(void *, uint32_t);
static uint32_t appearance_slot_free_hook(void *manager, uint32_t id) {
	replay_recorder_note_free(KIND_APPEARANCE, id, replay_recorder_thread_id());
	return reinterpret_cast<AppearanceSlotFreeFn>(replay_recorder_appearance_slot_free_original)(manager, id);
}
#endif

// fastcall names come out decorated (`@name@12`), so Rust takes the address
// from here rather than linking the function by name
extern "C" {
	void *replay_recorder_appearance_slot_free_hook = reinterpret_cast<void *>(&appearance_slot_free_hook);
}

// Windows string_id_freelist_push, Linux string_release: cdecl (u32 id), and
// both run only once the string is gone.
extern "C" uint32_t replay_recorder_string_free_hook(uint32_t id) {
	replay_recorder_note_free(KIND_STRING, id, replay_recorder_thread_id());
	return reinterpret_cast<IdFn>(replay_recorder_string_free_original)(id);
}

extern "C" uint32_t replay_recorder_obj_free_hook(uint32_t id) {
	replay_recorder_note_free(KIND_OBJ, id, replay_recorder_thread_id());
	return reinterpret_cast<IdFn>(replay_recorder_obj_free_original)(id);
}

extern "C" uint32_t replay_recorder_mob_free_hook(uint32_t id) {
	replay_recorder_note_free(KIND_MOB, id, replay_recorder_thread_id());
	return reinterpret_cast<IdFn>(replay_recorder_mob_free_original)(id);
}

// flick_build_message: cdecl (Value icon, Value target), each pushed as tag then
// data, on both platforms. It reports after the original instead of before:
// only a true return means the message in broadcast_message is whole and goes
// out to the clients.
using FlickFn = bool (*)(uint32_t, uint32_t, uint32_t, uint32_t);
extern "C" bool replay_recorder_flick_hook(uint32_t icon_tag, uint32_t icon_data, uint32_t target_tag, uint32_t target_data) {
	bool sent = reinterpret_cast<FlickFn>(replay_recorder_flick_original)(icon_tag, icon_data, target_tag, target_data);
	if (sent)
		replay_recorder_note_flick(replay_recorder_thread_id());
	return sent;
}

// send_message_to_client: cdecl (u16 client id, pushed as a dword) on both
// platforms. It sends broadcast_message to that client and returns 1, or
// returns 0 with its low byte clear when the client already has this message
// or has sound turned off. Reports after the original, only what was sent.
using ClientSendFn = uint32_t (*)(uint32_t);
extern "C" uint32_t replay_recorder_client_send_hook(uint32_t client) {
	uint32_t sent = reinterpret_cast<ClientSendFn>(replay_recorder_client_send_original)(client);
	if (sent & 0xFF)
		replay_recorder_note_client_send(client & 0xFFFF, replay_recorder_thread_id());
	return sent;
}

// animate_add_step: cdecl, twelve stack dwords on both platforms, the target
// Value first (tag, then data). Reports after the original so the tick reads
// the chain this call left. Linux's expiry sweep and atom deletion clear chains
// through a copy of this that never comes here; animation.rs re-reads every
// live chain each tick for that.
using AnimateFn = uint8_t (*)(uint32_t, uint32_t, const uint32_t *, const uint32_t *, uint32_t, uint32_t, float, float, int32_t, uint32_t, uint32_t, uint32_t);
extern "C" uint8_t replay_recorder_animate_hook(uint32_t tag, uint32_t data, const uint32_t *names, const uint32_t *values, uint32_t count, uint32_t tag_str, float time, float delay, int32_t loop, uint32_t easing, uint32_t flags, uint32_t command) {
	uint8_t result = reinterpret_cast<AnimateFn>(replay_recorder_animate_original)(tag, data, names, values, count, tag_str, time, delay, loop, easing, flags, command);
	replay_recorder_note_animate(tag & 0xFF, data, replay_recorder_thread_id());
	return result;
}

// turf_set_appearance: void (u32 appearance, u32 cell). Every turf var set that
// changes the look ends here, through set_locs_appearance or turf_set_dir.
// Windows cdecl; Linux takes them in eax and edx and is only ever reached by a
// tail jmp, with the stack still aligned the way SysV wants.
#ifdef _WIN32
using TurfSetAppearanceFn = void (*)(uint32_t, uint32_t);
static void turf_set_appearance_hook(uint32_t appearance, uint32_t cell) {
#else
using TurfSetAppearanceFn = void (__attribute__((regparm(2))) *)(uint32_t, uint32_t);
__attribute__((regparm(2))) static void turf_set_appearance_hook(uint32_t appearance, uint32_t cell) {
#endif
	replay_recorder_note_turf(cell, replay_recorder_thread_id());
	reinterpret_cast<TurfSetAppearanceFn>(replay_recorder_turf_set_appearance_original)(appearance, cell);
}

// turf_replace: cdecl void (Value context, u32 type, Value turf) on both
// platforms. `new /turf/x(T)` and `del(T)` end here without going near
// turf_set_appearance. Only tag 1 is a turf, and then the data is the cell; the
// original gives anything else a runtime error. It writes over its own
// argument slots, which is fine because these are a fresh copy.
using TurfReplaceFn = void (*)(uint32_t, uint32_t, uint32_t, uint32_t, uint32_t);
static void turf_replace_hook(uint32_t context_tag, uint32_t context_data, uint32_t type, uint32_t turf_tag, uint32_t turf_data) {
	if ((turf_tag & 0xFF) == 1)
		replay_recorder_note_turf(turf_data, replay_recorder_thread_id());
	reinterpret_cast<TurfReplaceFn>(replay_recorder_turf_replace_original)(context_tag, context_data, type, turf_tag, turf_data);
}

// turf_notify_clients: cdecl void (Value turf) on both platforms. Every cell
// writer calls it, and it is the only report of a cell changing area:
// turf_set_area, turf_set_area_by_type's inline copy on Windows and area_delete
// re-intern the cell themselves. The tag's upper bytes are whatever was on the
// stack, and the vis_contents callers can pass a cell past the map's end, which
// the scan drops.
using TurfNotifyFn = void (*)(uint32_t, uint32_t);
static void turf_notify_hook(uint32_t turf_tag, uint32_t turf_data) {
	if ((turf_tag & 0xFF) == 1)
		replay_recorder_note_turf(turf_data, replay_recorder_thread_id());
	reinterpret_cast<TurfNotifyFn>(replay_recorder_turf_notify_original)(turf_tag, turf_data);
}

// image_notify_clients: cdecl uint32_t (uint32_t image_id) on both platforms.
// Every change to an existing image's appearance, attachment or vis_contents
// ends here.
extern "C" uint32_t replay_recorder_image_notify_hook(uint32_t id) {
	replay_recorder_note_image_dirty(id, replay_recorder_thread_id());
	return reinterpret_cast<IdFn>(replay_recorder_image_notify_original)(id);
}

// image_delete: void (uint32_t id). cdecl on Windows, regparm(1) in eax on
// Linux. Reports before calling through, matching obj_free and mob_free.
#ifdef _WIN32
using ImageDeleteFn = void (*)(uint32_t);
static void image_delete_hook(uint32_t id) {
#else
using ImageDeleteFn = void (__attribute__((regparm(1))) *)(uint32_t);
__attribute__((regparm(1))) static void image_delete_hook(uint32_t id) {
#endif
	replay_recorder_note_image_free(id, replay_recorder_thread_id());
	reinterpret_cast<ImageDeleteFn>(replay_recorder_image_delete_original)(id);
}

// ClientValueSet::insert and ::erase back client.screen and client.images.
// Windows uses thiscall (self in ecx, callee-popped stack); Linux uses cdecl.
// Only report when a node was actually inserted (1) or erased (nonzero).
#ifdef _WIN32
using ClientSetInsertFn = int(__fastcall *)(void *, void *, uint32_t, uint32_t, uint32_t, uint32_t);
static int __fastcall client_set_insert_hook(void *self, void *edx, uint32_t a1, uint32_t a2, uint32_t a3, uint32_t a4) {
	int result = reinterpret_cast<ClientSetInsertFn>(replay_recorder_client_set_insert_original)(self, edx, a1, a2, a3, a4);
	if (result == 1)
		replay_recorder_note_container_dirty(reinterpret_cast<uintptr_t>(self), replay_recorder_thread_id());
	return result;
}
using ClientSetEraseFn = int(__fastcall *)(void *, void *, void *);
static int __fastcall client_set_erase_hook(void *self, void *edx, void *node) {
	int result = reinterpret_cast<ClientSetEraseFn>(replay_recorder_client_set_erase_original)(self, edx, node);
	if (result != 0)
		replay_recorder_note_container_dirty(reinterpret_cast<uintptr_t>(self), replay_recorder_thread_id());
	return result;
}
#else
using ClientSetInsertFn = int (*)(void *, uint32_t, uint32_t, uint32_t, uint32_t);
static int client_set_insert_hook(void *self, uint32_t a1, uint32_t a2, uint32_t a3, uint32_t a4) {
	int result = reinterpret_cast<ClientSetInsertFn>(replay_recorder_client_set_insert_original)(self, a1, a2, a3, a4);
	if (result == 1)
		replay_recorder_note_container_dirty(reinterpret_cast<uintptr_t>(self), replay_recorder_thread_id());
	return result;
}
using ClientSetEraseFn = int (*)(void *, void *);
static int client_set_erase_hook(void *self, void *node) {
	int result = reinterpret_cast<ClientSetEraseFn>(replay_recorder_client_set_erase_original)(self, node);
	if (result != 0)
		replay_recorder_note_container_dirty(reinterpret_cast<uintptr_t>(self), replay_recorder_thread_id());
	return result;
}
#endif

extern "C" {
	void *replay_recorder_turf_set_appearance_hook = reinterpret_cast<void *>(&turf_set_appearance_hook);
	void *replay_recorder_turf_replace_hook = reinterpret_cast<void *>(&turf_replace_hook);
	void *replay_recorder_turf_notify_hook = reinterpret_cast<void *>(&turf_notify_hook);
	void *replay_recorder_image_delete_hook = reinterpret_cast<void *>(&image_delete_hook);
	void *replay_recorder_client_set_insert_hook = reinterpret_cast<void *>(&client_set_insert_hook);
	void *replay_recorder_client_set_erase_hook = reinterpret_cast<void *>(&client_set_erase_hook);
}
