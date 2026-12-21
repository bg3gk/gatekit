#ifndef GATEKIT_H
#define GATEKIT_H
#include <stdint.h>
#include <stddef.h>
#ifdef __cplusplus
extern "C" {
#endif
enum { GK_ABI = 2, GK_PACKAGE_ROOT = 1, GK_PROFILE_ROOT, GK_RESOURCE, GK_CAMPAIGN, GK_STORAGE_READ = 7, GK_STORAGE_WRITE, GK_RESOLVED_RESOURCES, GK_RESOURCE_ACK };
enum { GK_RESOURCE_PREPARE = 1, GK_RESOURCE_COMMIT, GK_RESOURCE_ABORT };
enum { GK_READY = 1, GK_WORLD_ENTER, GK_WORLD_LEAVE, GK_BEFORE_SAVE, GK_AFTER_SAVE, GK_SHUTDOWN, GK_KEY_DOWN, GK_CATALOG_CHANGED, GK_RESOLVED, GK_RESEARCH, GK_RESOURCES_CHANGED };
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
enum { GK_PROVIDE = 1, GK_RESPOND, GK_SUBMIT, GK_RESULTS, GK_TRANSFORM, GK_REVISION };
typedef struct {
    uint32_t size, generation, request_stride, response_stride;
    const uint8_t *name;
    size_t name_len;
    const uint8_t *phase;
    uint32_t phase_len, reserved;
} GateKitOperation;
typedef int32_t (*GateKitHandler)(const uint8_t *, size_t, uint8_t *, size_t);
enum { GK_ATTACH = 1, GK_VERIFY, GK_DETACH, GK_VERIFY_GONE };
enum { GK_OK = 0, GK_REJECTED, GK_UNCERTAIN, GK_BINDING_LIMIT = 256 };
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
    size_t (*read)(void *, uint32_t, const uint8_t *, size_t, uint32_t, uint8_t *, size_t);
    int32_t (*write)(void *, uint32_t, uint64_t, const uint8_t *, size_t);
    int32_t (*subscribe)(void *, uint32_t, GateKitCallback);
    size_t (*localize)(void *, uint32_t, const uint8_t *, size_t, const GateKitParameter *, size_t, uint8_t *, size_t);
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
