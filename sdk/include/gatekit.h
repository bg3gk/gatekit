#ifndef GATEKIT_H
#define GATEKIT_H
#include <stdint.h>
#include <stddef.h>
#ifdef __cplusplus
extern "C" {
#endif
enum { GK_ABI = 2, GK_PACKAGE_ROOT = 1, GK_PROFILE_ROOT, GK_RESOURCE, GK_CAMPAIGN, GK_STORAGE_READ = 7, GK_STORAGE_WRITE, GK_RESOLVED_RESOURCES, GK_RESOURCE_ACK, GK_INAPI_PARTY_CONTROLLED,
       GK_INAPI_CHARACTER_HEALTH, GK_INAPI_CHARACTER_POSITION, GK_INAPI_CHARACTER_SNAPSHOT,
       GK_INAPI_WORLD_NEARBY, GK_INAPI_CHARACTER_SNAPSHOTS,
       GK_INAPI_CHARACTER_OPEN, GK_INAPI_OPEN_STATUS, GK_INAPI_OPEN_CANCEL,
       GK_INAPI_OPEN_KEY, GK_INAPI_CHARACTER_OPEN_WITH,
       GK_INAPI_COMBAT_REACTIONS, GK_INAPI_COMBAT_KEY, GK_INAPI_COMBAT_ANSWER,
       GK_INAPI_COMBAT_STATUS, GK_INAPI_COMBAT_CANCEL,
       GK_INAPI_COMBAT_SUBSCRIBE, GK_INAPI_COMBAT_NEXT, GK_INAPI_COMBAT_UNSUBSCRIBE,
       GK_INAPI_HEALTH_SUBSCRIBE, GK_INAPI_HEALTH_NEXT, GK_INAPI_HEALTH_UNSUBSCRIBE,
       GK_INAPI_ARM, GK_INAPI_DISARM,
       GK_INAPI_SPATIAL_SUBSCRIBE, GK_INAPI_SPATIAL_NEXT, GK_INAPI_SPATIAL_UNSUBSCRIBE,
       GK_INAPI_EXTENSION_NEXT, GK_INAPI_COMBAT_BEGIN = 41, GK_INAPI_COMBAT_INITIAL,
       GK_INAPI_SUMMARY, GK_INAPI_INSPECT, GK_INAPI_VIEW, GK_INAPI_UI,
       GK_INAPI_UI_KEY, GK_INAPI_UI_ACTIVATE, GK_INAPI_UI_STATUS, GK_INAPI_UI_CANCEL,
       GK_INAPI_COWER_BEGIN = 52, GK_INAPI_COWER_NEXT, GK_INAPI_COWER_COMMAND,
       GK_INAPI_COWER_UNSUBSCRIBE,
       GK_INAPI_DIALOGUE_READ, GK_INAPI_DIALOGUE_WATCH, GK_INAPI_DIALOGUE_NEXT,
       GK_INAPI_DIALOGUE_STOP, GK_INAPI_DIALOGUE_SUBMIT, GK_INAPI_DIALOGUE_STATUS,
       GK_INAPI_STORY_FLAG_BEGIN, GK_INAPI_STORY_FLAG_NEXT,
       GK_INAPI_STORY_FLAG_COMMAND, GK_INAPI_STORY_FLAG_UNSUBSCRIBE,
       GK_INAPI_ATTACK_BEGIN, GK_INAPI_ATTACK_NEXT,
       GK_INAPI_ATTACK_COMMAND, GK_INAPI_ATTACK_UNSUBSCRIBE,
       GK_INAPI_PARTY_BEGIN, GK_INAPI_PARTY_NEXT,
       GK_INAPI_PARTY_COMMAND, GK_INAPI_PARTY_UNSUBSCRIBE,
       GK_INAPI_ZONE_BEGIN, GK_INAPI_ZONE_NEXT,
       GK_INAPI_ZONE_COMMAND, GK_INAPI_ZONE_UNSUBSCRIBE,
       GK_INAPI_STATUS_CHANGE_BEGIN, GK_INAPI_STATUS_CHANGE_NEXT,
       GK_INAPI_STATUS_CHANGE_UNSUBSCRIBE, GK_INAPI_STATUS_REQUEST,
       GK_INAPI_STATUS_REPLY, GK_INAPI_STATUS_CANCEL,
       GK_INAPI_CREATION_READ, GK_INAPI_CREATION_WATCH, GK_INAPI_CREATION_NEXT,
       GK_INAPI_CREATION_STOP, GK_INAPI_CREATION_SUBMIT, GK_INAPI_CREATION_STATUS,
       GK_INAPI_TRADE_READ, GK_INAPI_TRADE_WATCH, GK_INAPI_TRADE_NEXT,
       GK_INAPI_TRADE_STOP, GK_INAPI_TRADE_SUBMIT, GK_INAPI_TRADE_STATUS,
       GK_INAPI_CHECK_READ, GK_INAPI_CHECK_WATCH, GK_INAPI_CHECK_NEXT,
       GK_INAPI_CHECK_STOP, GK_INAPI_CHECK_TOGGLE, GK_INAPI_CHECK_STATUS,
       GK_INAPI_PROPERTY_READ, GK_INAPI_PROPERTY_WATCH, GK_INAPI_PROPERTY_NEXT,
       GK_INAPI_PROPERTY_STOP, GK_INAPI_PROPERTY_EDIT, GK_INAPI_PROPERTY_STATUS,
       GK_INAPI_FOCUS_READ, GK_INAPI_FOCUS_WATCH, GK_INAPI_FOCUS_NEXT, GK_INAPI_FOCUS_STOP,
       GK_INAPI_INPUT_SUBMIT, GK_INAPI_INPUT_STATUS, GK_INAPI_INPUT_CANCEL,
       GK_INAPI_FRAME_REQUEST, GK_INAPI_FRAME_READ, GK_INAPI_FRAME_CANCEL,
       GK_INAPI_SPLIT_READ, GK_INAPI_SPLIT_WATCH, GK_INAPI_SPLIT_NEXT,
       GK_INAPI_SPLIT_STOP, GK_INAPI_SPLIT_SUBMIT, GK_INAPI_SPLIT_STATUS,
       GK_INAPI_KEYBOARD_READ, GK_INAPI_KEYBOARD_WATCH, GK_INAPI_KEYBOARD_NEXT,
       GK_INAPI_KEYBOARD_STOP, GK_INAPI_KEYBOARD_SUBMIT, GK_INAPI_KEYBOARD_STATUS,
       GK_INAPI_KEYBOARD_CANCEL, GK_INAPI_KEYBOARD_TEXT,
       GK_INAPI_MOUSE_READ, GK_INAPI_MOUSE_WATCH, GK_INAPI_MOUSE_NEXT,
       GK_INAPI_MOUSE_STOP, GK_INAPI_MOUSE_SUBMIT, GK_INAPI_MOUSE_STATUS,
       GK_INAPI_MOUSE_CANCEL,
       GK_INAPI_PAD_READ, GK_INAPI_PAD_WATCH, GK_INAPI_PAD_NEXT,
       GK_INAPI_PAD_STOP, GK_INAPI_PAD_SUBMIT, GK_INAPI_PAD_STATUS,
       GK_INAPI_PAD_CANCEL };
enum { GK_RESOURCE_PREPARE = 1, GK_RESOURCE_COMMIT, GK_RESOURCE_ABORT };
enum { GK_READY = 1, GK_WORLD_ENTER, GK_WORLD_LEAVE, GK_BEFORE_SAVE, GK_AFTER_SAVE, GK_SHUTDOWN, GK_KEY_DOWN, GK_CATALOG_CHANGED, GK_RESOLVED, GK_RESEARCH, GK_RESOURCES_CHANGED, GK_INAPI_WAKE };
enum { GK_CAN_SAVE = 1, GK_CAN_INPUT = 4, GK_CAN_WORLD = 8, GK_CAN_LOCALIZE = 16, GK_CAN_RESEARCH = GK_CAN_LOCALIZE << 1 };
enum { GK_LOCALE = 1, GK_MESSAGE, GK_HANDLE, GK_GAME_TEXT };
enum { GK_SPEAKER_FEMALE = 0x100, GK_SPEAKER_NEUTRAL = 0x200,
       GK_LISTENER_FEMALE = 0x400, GK_LISTENER_NEUTRAL = 0x800 };
enum { GK_TEXT = 1, GK_INTEGER, GK_NUMBER, GK_BOOLEAN, GK_MAX_PARAMETERS = 64 };
typedef struct {
    uint32_t size, kind;
    const uint8_t *name;
    size_t name_len;
    const uint8_t *text;
    size_t text_len;
    uint64_t bits;
} GateKitParameter;
typedef struct { uint32_t size, kind; uint64_t generation, value; } GateKitEvent;
typedef void (*GateKitCallback)(const GateKitEvent *);
enum { GK_PROVIDE = 1, GK_RESPOND, GK_SUBMIT, GK_RESULTS, GK_TRANSFORM, GK_REVISION,
       GK_PUBLISH, GK_LOOKUP, GK_INVOKE, GK_PARTICIPATE, GK_REMOVE, GK_RESOLVE, GK_CURRENT,
       GK_EMIT, GK_STREAM };
enum { GK_MAX_RECORD = 4096, GK_MAX_SCHEMA = 16384,
       GK_MAX_PROPOSALS = 32, GK_MAX_DECISION = 8192 };
typedef struct {
    uint32_t size, generation, request_stride, response_stride;
    const uint8_t *name;
    size_t name_len;
    const uint8_t *phase;
    uint32_t phase_len, reserved;
} GateKitOperation;
typedef int32_t (*GateKitHandler)(const uint8_t *, size_t, uint8_t *, size_t);
/* GateKitBinding.exclusive accepts 0 (shared), 1 (exclusive) or
   GK_EXCLUSIVE_RETAIN_ON_EXIT (exclusive module only). Only the latter
   receives GK_CLOSE_ON_EXIT at final shutdown. Return GK_RETAINED after
   closing admission for the group and preserving all dependencies through
   process exit, then GK_OK on successful GK_VERIFY of the installed entry.
   For physical removal return GK_OK and confirm GK_VERIFY_GONE.
   Rollback and live removal still use GK_DETACH and GK_VERIFY_GONE. */
enum { GK_ATTACH = 1, GK_VERIFY, GK_DETACH, GK_VERIFY_GONE, GK_CLOSE_ON_EXIT };
enum { GK_OK = 0, GK_REJECTED, GK_UNCERTAIN, GK_RETAINED, GK_BINDING_LIMIT = 256 };
enum { GK_EXCLUSIVE_RETAIN_ON_EXIT = 3 };
typedef struct { uint64_t world, entity, model, skeleton, generation; } GateKitInstance;
typedef struct {
    uint32_t size, phase;
    uint64_t key, revision, epoch;
    GateKitInstance instance;
} GateKitObservation;
typedef int32_t (*GateKitAdapter)(uint64_t key, uint64_t generation, uint32_t action);
typedef void (*GateKitObserver)(const GateKitObservation *);
typedef struct {
    uint32_t size, exclusive;
    uint64_t key;
    uint8_t image[32], module[32];
    uint64_t storage;
    GateKitInstance instance;
    uint32_t offset, length;
    const uint8_t *alias;
    size_t alias_len;
    const uint8_t *representation;
    size_t representation_len;
    GateKitAdapter adapter;
    GateKitObserver observer;
} GateKitBinding;
/* Finish existing tokens even across shutdown. LEAVE runs on the entering
   thread. Neither LEAVE nor RELEASE grants any access to game objects. */
enum { GK_FIELD_ENTER = 1, GK_FIELD_LEAVE, GK_FIELD_STORAGE, GK_FIELD_CLAIM,
       GK_FIELD_CURRENT, GK_FIELD_RELEASE, GK_FIELD_LIMIT = 8 };
typedef struct { uint32_t offset, length; } GateKitFieldRange;
typedef struct { uint64_t key; uint32_t phase; } GateKitBindingPhase;
typedef struct {
    uint32_t size, phase;
    uint64_t key, revision, epoch;
    GateKitInstance instance;
    uint64_t subkey;
    const uint8_t *family;
    size_t family_len;
    const uint8_t *representation;
    size_t representation_len;
    const GateKitFieldRange *ranges;
    size_t range_count;
    const GateKitBindingPhase *phases;
    size_t phase_count;
} GateKitFieldRequest;
typedef struct {
    uint32_t size, abi, build, reserved;
    uint64_t capabilities;
    void *context;
    void (*log)(void *, const uint8_t *, size_t);
    /* STORAGE_READ requests are scope NUL generation-decimal NUL owner NUL key.
       Empty owner selects the caller. Empty owner and key enumerate by index.
       Reply is owner NUL followed by schema fields and payload. Zero length
       means absent. SIZE_MAX means unavailable. For name "publication" pass
       the write ticket as index. Reply byte is pending 0, published 1, failed 2.
       STORAGE_WRITE takes scope NUL, schema fields, byte 1 and payload, or
       byte 0 alone after schema fields to delete. Scope is profile, campaign
       or save. Generation is zero for profile and the world generation otherwise.
       Schema fields are key, id, lowercase SHA-256, encoding, public or internal,
       each a NUL-terminated UTF-8 string. Writes return a positive publication
       ticket, zero for staged save, -1 unavailable, -2 unknown schema. */
    /* INAPI uses index zero, packed little-endian values and canonical UUID
       byte order. Each reply starts with status (0 success, 1 NoWorld,
       2 Unavailable, 3 Ambiguous, 4 Stale, 5 Changed, 6 Capacity, 7 Invalid,
       8 NotControlled, 9 AlreadyOpen, 10 Busy, 11 Locked, 12 Conflict,
       13 OutcomeUnknown, 14 Internal). A downstream action may have committed. Check
       its provider's receipt by key before considering a new request.
       Changed means differing data for the same identity. Fixed property replies end
       with revision u64 and age_micros u64. On error all bytes after status
       in a fixed reply are zero.
       PARTY_CONTROLLED takes an empty name. Its 53-byte reply contains
       world u64, player u32, UUID [16] and instance u64 between status and
       revision. For a single character pass world u64, UUID [16], instance u64 as
       the binary name (32 bytes) from this session. Between status and revision:
       HEALTH (25 bytes total) current and maximum i32 HP excluding temporary HP.
       POSITION (29 bytes total) world x, y, z f32 in metres with y vertical.
       SNAPSHOT (37 bytes total) both sets of fields, health first.
       Lists have at most 512 rows. Supply the full capacity in one read.
       A smaller buffer returns the required capacity without sampling.
       Reject SIZE_MAX or a returned count above capacity before decoding.
       A list error is one nonzero status byte with no rows.
       Capacity never returns a prefix.
       WORLD_NEARBY takes four finite f32 values x, y, z, radius in metres
       (radius >= 0, boundary included). Supply 29 + 37*512 bytes. Success
       is status, world u64, revision u64, age_micros u64, count u32, then
       count records of instance u64, UUID [16] (all zero if absent), kind
       u8 (1 character, 2 world container), x, y, z f32.
       SUMMARY takes an empty name. Supply 3103 bytes. Failure is one status
       byte. Success is status, world u64, fixed PARTY_CONTROLLED, HEALTH
       and POSITION replies (each with status), then a nearby status byte.
       Only on nearby success append revision u64, age_micros u64, total u32
       and min(total, 8) WORLD_NEARBY records within 15 metres excluding
       the controlled character. The selection reserves a place for the
       nearest identified container when available. If any bytes remain,
       read count u8 (0..4), discovery status u8, then count rows. Each
       row starts with its following length u16, then an extension schema
       (up to 512 bytes including its own length), registration token u64,
       event revision u64 (0 if unread), age in microseconds u64, status u8
       and, on success only, up to four packed response fields (128 bytes total).
       A standalone event with routing fields summary_world u64, uuid
       u8[16], instance u64 and status u8 is a summary publication.
       Status 0 publishes the value, 2 explicitly reports Unavailable.
       CHARACTER_SNAPSHOTS takes count u32 and count 32-byte targets.
       Supply 5 + 37*count bytes. Success is status, count u32, then one
       fixed SNAPSHOT reply including its own status per target in order.
       CHARACTER_OPEN (Fair action) takes a 32-byte actor target, player u32,
       and a 32-byte placed container target. Supply 17 bytes in one call.
       Success returns status, world u64 and ticket id u64. This means Host
       acceptance only. Every call requests a new action. Never repeat
       CHARACTER_OPEN after a missing or malformed response.
       OPEN_KEY takes an empty name. Supply 25 bytes. Success returns status,
       world u64, session u64 and key id u64. Keep these three nonzero fields
       before submitting a repeatable request.
       CHARACTER_OPEN_WITH (Fair action) takes the 68 CHARACTER_OPEN bytes
       followed by the 24 key bytes in reply order, excluding status. Supply
       17 bytes as for CHARACTER_OPEN. Resend the same 92 bytes to recover
       the original ticket in this session and world. Changing a bound
       request returns Conflict. An evicted key returns Stale.
       OPEN_STATUS and OPEN_CANCEL take world u64 and ticket id u64. Supply
       57 bytes. Cancelling observation cannot undo an issued action.
       The eight u8 fields after status are state (1 Queued, 2 Pending,
       3 Confirmed, 4 Rejected, 5 Expired, 6 UnknownCompletion, 7 Cancelled),
       dispatched, answer, world_seen, ui_seen, world_now, ui_now, reason.
       dispatched and *_seen are 0 or 1. answer and *_now use 0 unknown,
       1 no and 2 yes. Confirmed requires answer 2 and both *_seen flags.
       reason is zero or an error code. Six u64 values follow in order,
       dispatch_micros, world_micros, ui_micros, answer_micros,
       world_sample_micros and ui_sample_micros. They measure microseconds
       from acceptance to dispatch, first world effect, first matching UI,
       first matching UseStarted, last explicit world read and last explicit
       UI read after completion. Zero means absent. A completed read can
       return unknown with a nonzero sample time. Undersized buffers
       return required capacity without submitting or cancelling.
       COMBAT_REACTIONS takes an empty name. Supply 373 bytes. Success is
       status, count u32 (0 or 1), then one record per manual Opportunity
       Attack offer. Ambiguous or unverifiable offers return a list error.
       Each record has world, session, question and option (u64 each),
       player u32, four UUIDs (combat, event, reactor, provoker), available
       u8 (0 or 1, game availability), cost and points (u32 each, in
       Reaction Points), definition and action (128 bytes each, NUL-
       terminated ASCII with zero padding, empty action if unknown),
       then cost_state, accept_reason and decline_reason (u8 each).
       cost_state 1 means known, including free. States 0 unknown and
       2 unsupported resource require a zero cost field, no price implied.
       Each reason is 0 allowed or 1 unavailable. Accept can also report
       2 unknown action, 3 unknown cost, 4 unsupported resource or
       5 insufficient balance. Read each answer's reason independently.
       VIEW takes the local player u32 as its binary name. Supply 55 bytes.
       The fixed reply is status, world and session (u64 each), player u32,
       question and option (u64 each), reactor UUID [16], then accept and
       decline (u8 each, 0 hidden, 1 shown). These flags describe the UI
       only. A hidden accept has zero option. When neither control is
       shown the question and reactor are also zero. A failure leaves
       visibility unknown. Compare identities with COMBAT_REACTIONS.
       UI uses a binary name starting with tag u8. Tag 0 lists surfaces
       with no further input. Tag 1 lists children and takes a key, then
       offset u32 (start at zero). Tag 2 reads one key. A key is generation
       u64, id u64 (both nonzero) and player u32 (0 for shared). Keep it
       only within this session. Supply 8816 bytes. A native query can
       return Busy until its UI observation is available. Repeat that
       request in a later callback. A different UI request supersedes the
       pending one for this package. Never wait on the UI thread.
       Success is status, the exact request bytes, revision u64, UI sampling
       microseconds u64, next offset u32 (0 absent), complete u8 (0/1),
       count u8 (0..64), then count nodes. Incomplete lists cannot prove
       absence. Each node is key, parent id u64 (0 for a surface root),
       visual child count u32 (UINT32_MAX unknown), element visibility u8
       (0 unknown, 1 visible, 2 hidden, 3 collapsed), effective visibility
       and enabled u8 each (0 unknown, 1 no, 2 yes), then name, type and
       role. Each string is u16 (0 unknown, otherwise byte length plus one)
       and up to 255 UTF-8 bytes. Total text is at most 6144 bytes.
       PROPERTY_READ and PROPERTY_WATCH take a UI key. PROPERTY_NEXT and
       PROPERTY_STOP take the watch id u64. READ and NEXT return 32 bytes,
       status then a row consisting of key, revision u64 (nonzero), resolved
       Visibility u8 (1 visible, 2 hidden, 3 collapsed), local literal u8
       (same values or 0 absent) and editable u8 (0/1). PROPERTY_EDIT
       takes the expected row and a new local literal u8 (0 clears it).
       WATCH, STOP and EDIT return 9 bytes, status then id u64 (new watch,
       stopped watch or edit ticket). On failure the remaining bytes of
       these fixed replies are zero. PROPERTY_STATUS takes a ticket id u64
       and uses the DIALOGUE_STATUS reply format. Verify the observed
       effect separately. An edit never targets a replacement element.
       FOCUS_READ and FOCUS_WATCH take a shared UI key. FOCUS_NEXT and
       FOCUS_STOP take a watch id u64. READ and NEXT return 74 bytes,
       status then a row consisting of key, world u64, local user u32,
       controlled UUID [16], input session, device and revision u64 each,
       focused u8 (0/1). INPUT_SUBMIT takes this exact row, device kind
       u8 (1 keyboard), action u8 (1 Escape). INPUT_STATUS takes a ticket
       id u64 and uses the DIALOGUE_STATUS reply format. INPUT_CANCEL
       takes the ticket id and can only withdraw a pending press.
       KEYBOARD_READ and KEYBOARD_WATCH take no input. KEYBOARD_NEXT
       and KEYBOARD_STOP take a watch id u64. READ and NEXT return status
       then a 109-byte row with session, world, device and revision u64
       each, local player u32, page u8 (1 MainMenu, 2 LoadGame, 3 gameplay,
       4 SplashScreen, 5 other widget), zero-padded UTF-8 widget name [64]
       and visual focus u64 (0 absent). Shared menus have world and local 0.
       KEYBOARD_SUBMIT takes the exact row, physical USB keyboard usage u8
       (4..49, 51..56, 58..69, 72..82, 84..99, 104..115 or 224..231),
       hold u8 (0/1) and eight zero-padded distinct modifier bytes 224..231.
       To press a modifier as the main key, leave that array zeroed.
       KEYBOARD_STATUS takes the ticket id u64 and returns status then
       phase u8 (0 pending, 1 released, 2 rejected, 3 unknown, 4 held)
       and rejection code u8 (zero otherwise). KEYBOARD_CANCEL takes
       the ticket id and withdraws a pending press or requests release.
       Verify effects independently. Never replay an unknown outcome.
       KEYBOARD_TEXT takes a focused FOCUS_READ row without status,
       length u8 (1..128) and printable UTF-8 in a zero-padded 128-byte
       field. Follow that ticket with INPUT_STATUS and INPUT_CANCEL.
       KEYBOARD_WATCH, STOP, SUBMIT, CANCEL and TEXT return status and
       an id u64. Tickets and watches belong to one package generation.
       MOUSE_READ and MOUSE_WATCH take no input. MOUSE_NEXT and MOUSE_STOP
       take a watch id u64. READ and NEXT return status and a 125-byte row
       with session, world, device and revision u64 each, local player u32,
       zero-padded UTF-8 widget name [64], focus u64, width, height, x, y
       u32 each and virtual button mask u8. Coordinates in logical window
       units start at top left. Require x < width and y < height at each
       step. Only available on the Manager inactive desktop.
       MOUSE_SUBMIT takes this row with buttons clear, count u8 (1..16)
       and 16 steps, zeroing unused steps. Each is kind u8 and two i32
       values. Use 1 for absolute x,y, 2 for relative dx,dy, 5 for wheel
       x,y (-120..120, positive right and up, at least one nonzero).
       Kinds 3 down, 4 up and 6 double-click take a button and zero.
       Left, middle, right, X1, X2 are 1..5 with mask bit (button - 1).
       Up must match Down in the same submission. MOUSE_STATUS takes
       a ticket id u64 and returns the KEYBOARD_STATUS format. MOUSE_CANCEL
       takes a ticket id u64 and withdraws or releases the caller's input.
       MOUSE_WATCH, STOP, SUBMIT and CANCEL return status and id u64.
       FRAME_REQUEST takes the exact focus row and x, y, width, height
       u32 each in source pixels from top left. Keep the watch active.
       FRAME_READ and FRAME_CANCEL take a frame ticket id u64. WATCH,
       STOP, SUBMIT, REQUEST and both CANCEL replies are status and an
       id u64 (new or released). Fixed replies use zero padding on error.
       Supply 32870 bytes to FRAME_READ. Failure is a single status byte.
       Success consumes the frame and returns status, ticket u64,
       session [16] most significant byte first, surface generation and
       frame u64 each, source width, height, native format u32 each,
       Vulkan u8 (1 Vulkan format 44, 0 DXGI format 24), QPC in 100 ns
       units u64, submit, readback and copy times in microseconds u64
       each, x, y, width, height u32 each, then up to 32768 bytes of
       packed top-down sRGB RGB8. Confirm visible effects separately.
       DIALOGUE_READ takes an empty name. DIALOGUE_NEXT takes a watch id u64.
       Supply 65536 bytes. Busy means pending or occupied. Success is status,
       presence u8 (0 absent, 1 followed by a dialogue). The dialogue is
       revision u64, world u64, actor UUID [16], actor instance u64, player
       u32, dialog instance i32, node UUID [16], flags u8 (bits 0..4 show
       answers, allow skip, modal, active roll, check), count u8 (0..64), text,
       then count answers. Each answer is index u32, node UUID [16], enabled
       u8 (0 or 1), text. Text is byte count u32 and that many UTF-8 bytes.
       If bit 4 is set, the answers are followed by phase and DC (u8 each),
       skill and ability byte counts (u32 each, skill 1..1024, ability 0..1024),
       available action u8 (0 none, 1 tutorial, 2 start, 3 accelerate,
       4 continue), skipped u8 (0 or 1), outcome u8 (0 unknown, 1 failure,
       2 success), total i32 (zero if unknown), then the two UTF-8 labels.
       DIALOGUE_WATCH takes an empty name. DIALOGUE_STOP takes the watch id.
       DIALOGUE_SUBMIT takes revision u64, command u8 (0 skip, 1..4 actions
       above, 5 answer), and answer UUID [16] (nonzero only for command 5).
       Supply 9 bytes for these three operations. Success is status then id
       u64 (new watch, stopped watch, or new ticket respectively).
       DIALOGUE_STATUS takes a ticket id u64. Supply 3 bytes. Success is
       status, state u8 (0 pending, 1 dispatched, 2 rejected, 3 unknown)
       and rejection code u8 (zero unless rejected). Observe effects via
       the watch. A ticket alone cannot establish a dialogue transition.
       CREATION_READ and CREATION_NEXT use the same inputs and presence
       marker as DIALOGUE_READ and DIALOGUE_NEXT. Supply 16384 bytes.
       The observation is revision u64, player u32, page u8 (1 MainMenu,
       2 CharacterCreation), group u8 (1 Menu, 2 Gameplay, 3 Appearance,
       4 Other), option count u8, then modal, selected, displayed and the
       available options. Each string is byte count u8 and that many UTF-8
       bytes without NUL. Zero length means absent for the first three.
       CREATION_WATCH, CREATION_STOP and CREATION_STATUS follow the dialogue
       formats with independent watch and ticket ids. CREATION_SUBMIT takes
       revision u64, player u32, option byte count u8 (1..255) and a 255-byte
       field containing the UTF-8 option padded with zeros. Supply 9 bytes
       for status and ticket id u64. Verify model and label independently.
       STORY_FLAG_BEGIN takes the 32-byte controlled character target and
       a flag UUID [16] in canonical order. Supply 25 bytes. Success is
       status, world, session and subscription id (u64 each). Start at
       position zero and ARM STORY_FLAG_NEXT with the COMBAT_NEXT cursor
       format. STORY_FLAG_NEXT takes this cursor. Supply 46 bytes. Failure
       is one status byte. Success is status and tag u8 (0 idle, 1 update).
       An update adds the next cursor, set u32 (0 or 1), request u64
       (0 for the initial sample and passive changes). STORY_FLAG_COMMAND
       takes the last delivered cursor, operation u32 (0 read, 1 Cheat set,
       2 Cheat clear) and a strictly increasing nonzero request u64.
       Supply 45 bytes. Success is status and the exact 44 request bytes.
       This confirms admission only. Never replay an uncertain change.
       STORY_FLAG_UNSUBSCRIBE uses the COMBAT_UNSUBSCRIBE format. Closing
       the reader leaves any changes in place.
       STATUS_CHANGE_BEGIN takes the 32-byte target. Use the STORY_FLAG
       subscription, cursor, ARM and unsubscribe formats. STATUS_CHANGE_NEXT
       takes the cursor. Supply 183 bytes. The update after status and tag 1
       contains the next cursor, applied u8, name [128], cause UUID [16] and
       action i32. Tag 0 is idle. There is no initial snapshot.
       STATUS_REQUEST takes the target, action u8 (0 read, 1 create,
       2 apply, 3 remove), name [128], bonus u8 (1..4 on create), instance
       u64 (nonzero on remove). Zero unused fields. Use GK_TEMP_ followed
       by 1..55 uppercase ASCII letters, digits or underscores. All names
       are zero terminated and padded. Supply 25 bytes for status and the
       24-byte ticket in subscription format. ARM STATUS_REPLY at position
       zero to dispatch. STATUS_REPLY takes the ticket. Supply 4895 bytes.
       Success is status, ticket, Intelligence i32, bonus u8, count u8 and
       up to 32 rows of name [128], instance u64 and cause UUID [16].
       Apply and remove return the pre-command sample. Check effects
       independently. STATUS_CANCEL takes the ticket and echoes it after
       the status byte. Cancellation cannot reverse a submitted change.
       ATTACK_BEGIN takes two 32-byte targets (controlled actor, enemy).
       Use the STORY_FLAG subscription, cursor, ARM and unsubscribe formats.
       ATTACK_COMMAND uses the same command and echo formats with operation
       0 read, 1 attack, 2..20 install a critical threshold (Cheat), 21 remove.
       ATTACK_NEXT takes the cursor. Supply 170 bytes. As for STORY_FLAG_NEXT,
       an update includes the new cursor. The remaining 136 bytes contain
       actor, enemy and combat handles (u64 each), round, active, available,
       actions (u32 each), enemy HP i32, weapon UUID [16], spell u32 (0 none,
       1 melee, 2 ranged), installed threshold i32 (0 off), Story action i32,
       observed spell u32, damage i32, CriticalHitBy u32, outcome u32
       (0 sample, 1 use, 2 miss, 3 damage, 4 other zero damage), request u64
       (0 baseline or passive), original, applied and returned thresholds,
       natural die, total and DC (i32 each), classification u32 (0 ordinary,
       1 critical hit, 2 critical miss), restored u32 and adapter time in ns
       u64. A zero returned threshold means that optional value is unknown.
       A zero natural die means no verified roll. Never use a
       command echo as evidence of damage or retry an uncertain attack.
       A read at an attack result cursor includes the recorded action ID,
       spell and roll if observed, with fresh HP and actions and outcome 0.
       COMBAT_KEY takes an empty name. Supply 25 bytes. Success is status
       followed by world, session and reservation id (u64 each).
       COMBAT_ANSWER (Fair) takes the first four u64 fields of the offer,
       decision u8 (1 accept, 2 decline) and the three u64 reservation
       fields, 57 bytes total. Repeat only this exact input after a lost
       response. Supply 25 bytes. Success is status, world, session and
       ticket id (u64 each). Acceptance alone proves no game outcome.
       COMBAT_STATUS and COMBAT_CANCEL take the 24 ticket bytes. Supply
       171 bytes. Cancellation ends the wait without declining the reaction.
       After status come ten u8 fields: state (1 Queued, 2 Pending,
       3 Confirmed, 4 Rejected, 6 UnknownCompletion, 7 Cancelled),
       dispatched (0 or 1), requested decision, manual, resolved, resumed,
       attack, hit (these five use 0 unknown, 1 no, 2 yes), reason (zero or
       error code), cost_known (0 or 1). Then before and after u32 Reaction
       Points, attack_id i32, dispatch_micros and completion_micros (u64
       elapsed since acceptance, zero if absent), expected_cost u32 (zero
       for decline), actual_action (128 bytes, same format as action).
       Compare balances only when cost_known is 1. A miss can be confirmed.
       COMBAT_SUBSCRIBE takes an empty name and requires an immediately
       available snapshot. COMBAT_NEXT takes the last
       cursor (world, session, subscription id, position, all u64). Supply
       403 bytes for either. An error is one status byte. Success starts
       with zero and a u8 tag. Tag 0 ends the reply (no update). Tags 1
       Snapshot, 2 Appeared, 3 Changed, 4 Ended and 5 Gap include a cursor
       then one state byte. State 255 adds a COMBAT_REACTIONS offer (the
       last offer for Ended). State 0 means empty for Snapshot or Gap.
       A Gap may instead carry an error code as its state. Resume from
       the Gap cursor with its replacement state. Ended proves no action.
       To wait for the first snapshot, call COMBAT_BEGIN once with an
       empty name. Supply 25 bytes. Success returns status followed by
       world, session and subscription id (u64 each). ARM COMBAT_INITIAL
       with those 24 bytes and position 0. On readiness or wake, pass
       only the 24 bytes to COMBAT_INITIAL. Supply 403 bytes. Expect
       a Snapshot for this subscription or a one-byte error. Use the
       returned position for COMBAT_NEXT. Disarm an outstanding wait
       and unsubscribe even on cancellation or delivery failure.
       COMBAT_UNSUBSCRIBE takes the first 24 cursor bytes. Supply 25 bytes.
       Success echoes the subscription after status. No ticket is affected.
       HEALTH_SUBSCRIBE takes the 32-byte character target. HEALTH_NEXT
       takes the same cursor format as COMBAT_NEXT. Supply 43 bytes for
       either. On success the tag is 0 idle (end of reply), 1 Snapshot,
       2 Changed, 3 Ended or 4 Gap. Each nonzero tag adds a cursor and a
       state byte (0 absent, error code unknown, 255 present followed by
       current and maximum i32). HEALTH_UNSUBSCRIBE uses the same request
       and reply as COMBAT_UNSUBSCRIBE.
       SPATIAL_SUBSCRIBE takes the 32-byte centre target and an inclusive
       radius (finite f32 metres, nonnegative). SPATIAL_NEXT takes the
       same cursor format as COMBAT_NEXT. Supply 9509 bytes for either.
       An error is one status byte. Success starts with zero and a u8
       tag. Tag 0 ends the reply (idle). Other tags include a cursor.
       Tags 1 Snapshot and 5 Gap add one full list of members. Tag 2
       Changed adds three lists in order: entered, left without a known
       cause, removed with confirmed destruction. Apply them together.
       Exits carry prior coordinates. Each list starts with a u8 count
       followed by that many WORLD_NEARBY character rows. At most 128
       members or combined exits. Tag 6 Gap adds an error byte (unknown
       membership). Discard prior state on either Gap. Tags 3 CenterLost
       and 4 WorldEnded terminate the stream, with no additional data.
       SPATIAL_UNSUBSCRIBE uses the same format as COMBAT_UNSUBSCRIBE.
       Subscribe to INAPI_WAKE inside a native world callback before ARM.
       ARM and DISARM take the NEXT or COMBAT_INITIAL key u32, a unique nonzero token
       u64 and the 32-byte cursor. Supply 2 bytes. After status ARM returns
       1 if already readable, 0 if waiting. DISARM returns 0 and affects
       only the matching token. One wait per reader. INAPI_WAKE carries the
       original world and token. Read the armed operation for its result. Ignore late
       wakes for cancelled tokens. Rust futures own this event handler. */
    size_t (*read)(void *, uint32_t, const uint8_t *, size_t, uint32_t, uint8_t *, size_t);
    int32_t (*write)(void *, uint32_t, uint64_t, const uint8_t *, size_t);
    int32_t (*subscribe)(void *, uint32_t, GateKitCallback);
    size_t (*localize)(void *, uint32_t, const uint8_t *, size_t, const GateKitParameter *, size_t, uint8_t *, size_t);
    /* Exchange extensions PUBLISH through STREAM. Use index-free packed
       little-endian records. Supply full reply capacity once. Return value
       is byte count or SIZE_MAX. Each reply starts with INAPI status u8.
       Nonzero status is the entire error reply. Never infer that a missing
       action reply means the action had no effect.

       Text is length u16 then that many nonempty UTF-8 bytes without control
       characters. Schema is length u16 including itself, operation text,
       generation u32, phase text (query, action, transform or event), fair u8
       (0 Cheat, 1 Fair), allow_cancel u8 (0/1, transform only), description
       text, example text (JSON object, 64-bit integers as decimal strings),
       then request and response layouts. Side is client. Calls and references
       are world-scoped. Operation is package ID slash local name. Each layout
       is field count u8 (1..64), then per field name text, scalar text
       (u8/u32/i32/u64/i64), array u8 (0/1), element count u16 (positive,
       one for scalars). GateKitOperation must agree with the schema. All
       IDs are nonzero u64. Pass ticket 0 and null handler unless specified.

       Event layouts describe the routing key and fact. Only an event
       schema may append one complete query schema within its length.
       The query must share its owner and exact request layout.

       PUBLISH takes a schema and a handler (null for transform or event).
       An event may set ticket to the source token to replace.
       PARTICIPATE takes a transform schema and a handler. Set ticket to
       a previous token to replace that registration. Both return a token.
       LOOKUP takes a query/action/event schema and returns token then world.
       INVOKE takes token as ticket and world, schema and one request as
       input. Success returns one response. RESOLVE during an action takes
       the published transform token as ticket and schema and one request
       as input. Supply GK_MAX_DECISION + 1 bytes. REMOVE (ticket = token)
       and CURRENT (ticket = call ID) take null operation and no input.
       Both return status only.

       EMIT inside the owner's action takes the event token as ticket,
       event schema, one key, one fact and, for a linked query, one new
       query response. Returns status only. One successful EMIT per action
       invocation commits the publication. Complete the protected state
       update before allowing another read. Never repeat an applied action
       to recover a missing notification.

       STREAM takes the event token as ticket, event schema, world,
       position u64 (UINT64_MAX opens at the tail), watch u8 (0 facts,
       1 include linked query state), then one key. Supply room for
       status, position u64, action call ID u64 (0 if no fact), one fact
       and, when watching, one query response. Success returns position
       and call ID. Append a fact only for nonzero call ID. Append query
       state only when watching and either opening or receiving a fact.
       Opening never delivers past facts. Advance to the returned position
       even on an empty read. Changed means history loss. Open again for
       a new baseline. Stale requires fresh lookup.
       ARM/DISARM with GK_INAPI_EXTENSION_NEXT use world, source token,
       source token, position as cursor. A wake can concern another key.
       Read STREAM again and arm from the new position if necessary.

       Handler input is world, call ID, caller text (at most 128 bytes) and
       one request. Output is exactly one response. Return INAPI status.
       Transform request contains original i32. Response contains kind u8
       (0 abstain, 1 replace, 2 cancel) then value i32 (zero unless replacing).
       Do not wait, call Host or change state inside a transform handler.
       A decision is original i32, value i32, reason u8 (0 original,
       1 replaced, 2 conflict, 3 cancelled, 4 invalid), count u8, then per
       participant owner text, token, kind and value (also 3/0 for invalid).
       Skip the write on cancelled or invalid. */
    size_t (*exchange)(void *, uint32_t, const GateKitOperation *, GateKitHandler, uint64_t,
                       const uint8_t *, size_t, uint8_t *, size_t);
    uint64_t (*replace_bindings)(void *, uint64_t, const GateKitBinding *, size_t);
    int32_t (*notify)(void *, uint64_t key, uint64_t revision, uint32_t phase, uint64_t epoch);
    uint64_t (*fields)(void *, uint32_t action, uint64_t token, const GateKitFieldRequest *);
} GateKitApi;
/* Return zero to finish initialization. On failure release local resources
   before returning. After success a registered GK_SHUTDOWN callback can run
   before GK_READY if registration or startup fails. */
int32_t GateKitPluginInit(const GateKitApi *);
#ifdef __cplusplus
}
#endif
#endif
